//! Edit a portable Studio draft without a graphics context or a running seat.
mod app;
mod audition;
mod bench;
mod commands;
mod completion;
mod document;
mod export;
mod fonts;
mod ipc;
mod isolation;
mod jobs;
mod journey;
mod media;
mod metrics;
mod project;
mod scene;
mod story;
mod timeline;
mod transport;
mod ui;
mod window;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MANIFEST: &str = include_str!("../../../../hexrain/controls.json");
const SCENE: &str = include_str!("../../../../hexrain/scenes/wallpaper.json");
const PHASES: [&str; 7] = [
    "boot", "luks", "greeter", "desktop", "lock", "unlock", "shutdown",
];
const HELP: &str = "halmasuit studio open [DRAFT.json|SHADER.glsl]
halmasuit studio list
halmasuit studio attach TARGET status|watch|COMMAND|JSON
halmasuit studio describe hexrain|SHADER.glsl [--json]
halmasuit studio get KEY [--phase PHASE]
halmasuit studio set KEY VALUE [--phase PHASE [--duration-ms N] [--delay-ms N] [--easing linear|smoothstep]]
halmasuit studio reset KEY [--phase PHASE]
halmasuit studio resolve [--phase PHASE]
halmasuit studio scene --phase PHASE
halmasuit studio seek PHASE [--progress 0..1]
halmasuit studio capture FILE.png [OPTIONS]
halmasuit studio profile [OPTIONS]
halmasuit studio sweep KEY MIN..MAX [--step N] [OPTIONS]
halmasuit studio compare BEFORE.png AFTER.png

Render options: --phase desktop --progress 0..1|auto --ms N --bundle DIR
                --heads 1 --size 1280x720 --hz 120
Profile/sweep:  --frames 120 --warmup 8 --samples
Seek/capture:   --frame INDEX --frames COUNT to replay a zero-based sample
Use --phase login for the greeter-to-desktop turn. --progress auto samples
a whole transition. Set --ms for an exact shader clock. --samples adds raw timings.

Use --draft PATH to select a file (default halmasuit-studio.json).
Only set and reset write the draft. Bare numbers use storage units.
Phase names: boot, luks, greeter, desktop, lock, unlock, shutdown.
All results are JSON. Scene exports static Hexrain targets only.";

#[derive(Deserialize)]
struct Transition {
    default: Target,
    max_ms: u32,
    easings: Vec<String>,
}

#[derive(Deserialize)]
struct Manifest {
    transition: Transition,
    controls: BTreeMap<String, Control>,
}

#[derive(Deserialize)]
struct Control {
    #[serde(rename = "type")]
    kind: String,
    binding: String,
    default: Value,
    min: Option<f64>,
    step: Option<f64>,
    max: Option<f64>,
    unit: Option<String>,
    animatable: bool,
    #[serde(rename = "phaseDefaults")]
    phase_defaults: Option<BTreeMap<String, Value>>,
}

impl Control {
    fn valid(&self, value: &Value) -> bool {
        match self.kind.as_str() {
            "color" => value.as_str().is_some_and(|s| {
                s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit())
            }),
            "integer" | "float" => value.as_f64().is_some_and(|n| {
                self.min.is_some_and(|min| n >= min)
                    && self.max.is_some_and(|max| n <= max)
                    && (self.kind != "float" || n.abs() <= f64::from(f32::MAX))
                    && (self.kind != "integer" || n.fract() == 0.0)
            }),
            _ => false,
        }
    }

    fn parse(&self, raw: &str) -> io::Result<Value> {
        if self.kind == "color" {
            return Ok(json!(raw));
        }
        let unit = self.unit.as_deref().unwrap_or("");
        let degrees = unit == "rad" && raw.ends_with("deg");
        let number = raw
            .strip_suffix(if degrees { "deg" } else { unit })
            .unwrap_or(raw);
        let n = number.parse::<f64>().map_err(io::Error::other)?;
        let n = if degrees { n.to_radians() } else { n };
        if self.kind == "integer" && n.fract() == 0.0 {
            return Ok(json!(
                format!("{n:.0}").parse::<i64>().map_err(io::Error::other)?
            ));
        }
        Ok(json!(n))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    // The manifest supplies timing alone. Draft targets must pass Control::valid.
    #[serde(default)]
    value: Value,
    duration_ms: u32,
    delay_ms: u32,
    easing: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edits {
    base: BTreeMap<String, Value>,
    phases: BTreeMap<String, BTreeMap<String, Target>>,
}

impl Manifest {
    fn set_target(
        &self,
        edits: &mut Edits,
        phase: &str,
        key: &str,
        value: Value,
        flags: &mut BTreeMap<&str, &str>,
    ) -> io::Result<()> {
        let target = edits
            .phases
            .entry(phase.to_owned())
            .or_default()
            .entry(key.to_owned())
            .or_insert_with(|| self.transition.default.clone());
        target.value = value;
        if let Some(duration) = flags.remove("--duration-ms") {
            target.duration_ms = duration.parse().map_err(io::Error::other)?;
        }
        if let Some(delay) = flags.remove("--delay-ms") {
            target.delay_ms = delay.parse().map_err(io::Error::other)?;
        }
        if let Some(easing) = flags.remove("--easing") {
            easing.clone_into(&mut target.easing);
        }
        Ok(())
    }

    fn control(&self, key: &str) -> io::Result<&Control> {
        self.controls
            .get(key)
            .ok_or_else(|| io::Error::other(format!("unknown Hexrain control {key}")))
    }

    fn validate(&self, edits: &Edits) -> io::Result<()> {
        for (key, value) in &edits.base {
            let c = self.control(key)?;
            if c.phase_defaults.as_ref().is_some_and(|p| !p.is_empty()) || !c.valid(value) {
                return Err(io::Error::other(format!("invalid base value for {key}")));
            }
        }
        for (phase, targets) in &edits.phases {
            check_phase(phase)?;
            for (key, target) in targets {
                let c = self.control(key)?;
                if !c.animatable
                    || !c.valid(&target.value)
                    || target.duration_ms > self.transition.max_ms
                    || target.delay_ms > self.transition.max_ms
                    || !self.transition.easings.contains(&target.easing)
                {
                    return Err(io::Error::other(format!(
                        "invalid target for {phase}.{key}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn resolve(&self, edits: &Edits, phase: Option<&str>) -> Value {
        let mut values = json!({});
        for (key, c) in &self.controls {
            let target = phase.and_then(|p| edits.phases.get(p)?.get(key));
            let default = phase.and_then(|p| c.phase_defaults.as_ref()?.get(p));
            values[key] = target
                .map(|t| &t.value)
                .or(default)
                .or_else(|| edits.base.get(key))
                .unwrap_or(&c.default)
                .clone();
        }
        values
    }

    fn scene(&self, values: &Value) -> io::Result<Value> {
        let mut scene: Value = serde_json::from_str(SCENE)?;
        scene["shader"]["scatterPitch"] = json!(4);
        for (key, c) in &self.controls {
            if let Some((section @ ("shader" | "harness"), field)) = c.binding.split_once('.') {
                scene[section][field] = values[key].clone();
            }
        }
        Ok(scene)
    }
}

fn check_phase(phase: &str) -> io::Result<()> {
    if PHASES.contains(&phase) {
        Ok(())
    } else {
        Err(io::Error::other(format!("unknown phase {phase}")))
    }
}

fn load(path: &Path) -> io::Result<(Value, Edits, Option<Vec<u8>>)> {
    let (draft, original): (Value, _) = match fs::read(path) {
        Ok(bytes) => (serde_json::from_slice(&bytes)?, Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (
            json!({"format":"halmasuit-studio-draft", "version":1}),
            None,
        ),
        Err(error) => return Err(error),
    };
    if draft["format"] != "halmasuit-studio-draft" || draft["version"] != 1 {
        return Err(io::Error::other("unsupported Studio draft"));
    }
    let edits = match draft.get("controls") {
        None => Edits::default(),
        Some(controls) => serde_json::from_value(controls["hexrain"].clone())?,
    };
    Ok((draft, edits, original))
}

struct Arguments<'a> {
    words: Vec<&'a str>,
    flags: BTreeMap<&'a str, &'a str>,
}

fn parse_args(args: &[String]) -> io::Result<Arguments<'_>> {
    let invalid = || io::Error::other(HELP);
    let mut words = Vec::new();
    let mut flags = BTreeMap::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if arg == "--json" {
            continue;
        }
        if arg == "--samples" {
            flags.insert(arg, "true");
        } else if arg.starts_with("--") {
            if flags
                .insert(arg, iter.next().ok_or_else(invalid)?)
                .is_some()
            {
                return Err(invalid());
            }
        } else {
            words.push(arg);
        }
    }
    Ok(Arguments { words, flags })
}

fn execute(args: &[String]) -> io::Result<Value> {
    let invalid = || io::Error::other(HELP);
    let Arguments { words, mut flags } = parse_args(args)?;
    if words == ["describe", "hexrain"] && flags.is_empty() {
        return Ok(serde_json::from_str(MANIFEST)?);
    }
    if let ["describe", shader] = words.as_slice()
        && flags.is_empty()
    {
        return commands::describe(Path::new(shader));
    }
    let draft_path = flags.remove("--draft");
    let path = Path::new(draft_path.unwrap_or("halmasuit-studio.json"));
    if let ["compare", before, after] = words.as_slice()
        && flags.is_empty()
    {
        return bench::compare(Path::new(before), Path::new(after));
    }
    let render = matches!(
        words.first(),
        Some(&("seek" | "profile" | "capture" | "sweep"))
    );
    if draft_path.is_some() && render && !path.try_exists()? {
        return Err(io::Error::other(format!(
            "draft not found: {}",
            path.display()
        )));
    }
    let manifest: Manifest = serde_json::from_str(MANIFEST)?;
    let destination = matches!(words.first(), Some(&("set" | "reset")))
        .then(|| project::destination(path))
        .transpose()?;
    let (mut draft, mut edits, original) = load(destination.as_deref().unwrap_or(path))?;
    manifest.validate(&edits)?;
    if render {
        return bench::run(&manifest, &edits, &words, flags, &draft);
    }
    let phase = flags.remove("--phase");
    if let Some(p) = phase {
        check_phase(p)?;
    }
    let key = match words.as_slice() {
        ["resolve"] => None,
        ["scene"] if phase.is_some() => None,
        ["get", key] => Some(*key),
        ["reset", key] => {
            if let Some(p) = phase {
                if let Some(map) = edits.phases.get_mut(p) {
                    map.remove(*key);
                    if map.is_empty() {
                        edits.phases.remove(p);
                    }
                }
            } else {
                edits.base.remove(*key);
            }
            Some(*key)
        }
        ["set", key, raw] => {
            let value = manifest.control(key)?.parse(raw)?;
            if let Some(p) = phase {
                manifest.set_target(&mut edits, p, key, value, &mut flags)?;
            } else {
                edits.base.insert((*key).to_owned(), value);
            }
            Some(*key)
        }
        _ => return Err(invalid()),
    };
    if !flags.is_empty() {
        return Err(invalid());
    }
    manifest.validate(&edits)?;
    let values = manifest.resolve(&edits, phase);
    if let Some(key) = key {
        let c = manifest.control(key)?;
        if let Some(path) = destination {
            draft["controls"]["hexrain"] = serde_json::to_value(&edits)?;
            project::persist(&path, &draft, original.as_deref())?;
        }
        let target = phase.and_then(|p| edits.phases.get(p)?.get(key));
        return Ok(
            json!({"key":key, "phase":phase, "value":values[key], "unit":c.unit, "target":target}),
        );
    }
    if words == ["scene"] {
        manifest.scene(&values)
    } else {
        Ok(values)
    }
}

pub(super) fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    if args.is_empty() || args == ["--help"] || args == ["help"] {
        println!("{HELP}");
    } else {
        return commands::run(&args);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Keep process-wide environment changes out of the parallel test runner.
    // Require a fresh completion marker even if libtest selects zero tests.
    pub(super) fn in_runtime(
        cases: &[&str],
        check: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        const CASE: &str = "HALMASUIT_TEST_RUNTIME_CASE";
        const DONE: &str = "HALMASUIT_TEST_RUNTIME_DONE";
        if let Ok(case) = std::env::var(CASE) {
            assert!(cases.contains(&case.as_str()));
            check(&case)?;
            return fs::write(std::env::var_os(DONE).unwrap(), case);
        }
        for case in cases {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir()?;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
            let done = dir.path().join("done");
            let mut child = std::process::Command::new(std::env::current_exe()?);
            child
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CASE, case)
                .env(DONE, &done)
                .env("HALMASUIT_PREVIEW_RENDER_NODE", dir.path().join("absent"));
            match *case {
                "private" => child.env("XDG_RUNTIME_DIR", dir.path()),
                "invalid" => {
                    let file = dir.path().join("file");
                    fs::write(&file, [])?;
                    child.env("XDG_RUNTIME_DIR", file)
                }
                "absent" => child.env_remove("XDG_RUNTIME_DIR"),
                _ => unreachable!(),
            };
            assert!(child.status()?.success(), "{case}");
            assert_eq!(
                fs::read_to_string(done).as_deref().ok(),
                Some(*case),
                "child did not complete {case} checks"
            );
        }
        Ok(())
    }

    #[test]
    fn file_render_rejects_invalid_pass_text_before_egl() -> io::Result<()> {
        in_runtime(&["private"], |_| invalid_pass())
    }

    fn invalid_pass() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("draft.json");
        let draft = json!({"format":"halmasuit-studio-draft","version":1,
            "assets":{"hexrain":{"files":{"chrome_hexrain.frag":42}}}});
        fs::write(&path, draft.to_string())?;
        for command in ["capture out.png", "profile", "sweep frontSunCount 0..3"] {
            let mut args: Vec<_> = command.split_whitespace().map(String::from).collect();
            args.extend(["--draft".into(), path.display().to_string()]);
            for extra in [&[][..], &["--bundle", "."]] {
                let mut input = args.clone();
                input.extend(extra.iter().copied().map(String::from));
                let err = execute(&input).unwrap_err();
                assert!(
                    err.to_string().contains("chrome_hexrain.frag"),
                    "{command}: {err}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn defaults_match_the_shipped_scene() -> io::Result<()> {
        let manifest: Manifest = serde_json::from_str(MANIFEST)?;
        let spec: Value = serde_json::from_str(MANIFEST)?;
        let mut original: Value = serde_json::from_str(SCENE)?;
        original["shader"]["scatterPitch"] = json!(4);
        let edits = Edits::default();
        assert_eq!(manifest.scene(&manifest.resolve(&edits, None))?, original);
        for (key, c) in &manifest.controls {
            let meta = &spec["controls"][key];
            for field in ["group", "label", "description"] {
                assert!(meta[field].as_str().is_some_and(|s| !s.is_empty()), "{key}");
            }
            assert!(c.valid(&c.default), "{key}");
            if c.kind != "color" {
                assert!(meta["step"].as_f64().is_some_and(|step| step > 0.));
            }
            if let Some(defaults) = &c.phase_defaults {
                for phase in PHASES {
                    assert!(c.valid(&defaults[phase]));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn edits_round_trip_without_losing_web_settings() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("draft.json");
        fs::write(
            &file,
            r#"{"format":"halmasuit-studio-draft","version":1,"assets":{"keep":1}}"#,
        )?;
        let cmd = |line: &str| {
            let mut words: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            words.extend(["--draft".to_owned(), file.display().to_string()]);
            execute(&words)
        };
        cmd("set frontSunCount 6")?;
        cmd("set frontSunCount 0 --phase lock")?;
        cmd("set colorPrimary #112233")?;
        let tilt = cmd(
            "set tiltMax 8deg --phase desktop --duration-ms 1200 --delay-ms 50 --easing linear",
        )?;
        assert_eq!(tilt["target"]["duration_ms"], 1200);
        assert_eq!(
            cmd("set tiltMax 8deg --phase desktop")?["target"],
            tilt["target"]
        );
        let scene = cmd("scene --phase desktop")?;
        assert_eq!(scene["shader"]["tiltMax"], 8_f64.to_radians());
        assert_eq!(scene["shader"]["colorPrimary"], "#112233");
        assert_eq!(scene["shader"]["frontSunCount"], 6);
        assert_eq!(cmd("resolve --phase lock")?["frontSunCount"], 0);
        assert_eq!(cmd("resolve --phase lock")?["stage"], 2);
        assert_eq!(cmd("reset frontSunCount --phase lock")?["value"], 6);
        assert_eq!(cmd("reset frontSunCount")?["value"], 3);
        assert_eq!(load(&file)?.0["assets"]["keep"], 1);
        let before = fs::read(&file)?;
        for line in [
            "set tiltMax 8",
            "set tiltMax NaN",
            "set frontSunCount 1.5",
            "set frontSunCount 11",
            "set colorPrimary #fff",
            "set stage 2",
            "set unknown 1",
            "set speed 1 --phase missing",
            "set speed 1 --delay-ms 10",
            "set speed 1 --phase boot --easing unknown",
            "set stage 0 --phase lock --duration-ms 60001",
            "set flipDuration 0.5 --phase desktop",
        ] {
            assert!(cmd(line).is_err(), "{line}");
            assert_eq!(fs::read(&file)?, before);
        }
        Ok(())
    }

    #[test]
    fn offline_edits_respect_gui_snapshots_and_shader_paths() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("draft.json");
        let set = |path: &Path| {
            execute(&[
                "set".into(),
                "frontSunCount".into(),
                "6".into(),
                "--draft".into(),
                path.display().to_string(),
            ])
        };
        assert!(set(&dir.path().join("new.glsl")).is_err());
        let mut project = project::Project::open(None)?;
        project.save(&path)?;
        let (stale, _, original) = load(&path)?;
        set(&path)?;
        assert!(project::persist(&path, &stale, original.as_deref()).is_err());
        assert!(project.save(&path).is_err());
        assert_eq!(load(&path)?.1.base["frontSunCount"], 6);
        Ok(())
    }
}
