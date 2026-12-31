//! Export only a wallpaper representable by the current production module.
//! Project strings are data. Neither Nix syntax nor filenames come from users.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use nix::fcntl::{AT_FDCWD, RenameFlags, renameat2};
use serde_json::{Value, json};

use super::jobs::Inputs;
use super::{Edits, MANIFEST, Manifest, PHASES};
use crate::wallpaper::Phase;

#[cfg(test)]
mod tests;

const EVENTS: [&str; 7] = [
    Phase::Boot.name(),
    halmasuit_events::canonical_name(&halmasuit_introspect::Event::LuksPromptShown).unwrap(),
    Phase::Greeter.name(),
    Phase::Desktop.name(),
    Phase::Locked.name(),
    Phase::Desktop.name(),
    Phase::Shutdown.name(),
];

// Paths in the portable JSON are relative to the generated module. Coerce
// each selected file separately so siblings never enter the store.
const MODULE: &str = r#"{ lib, ... }:
let
  wp = builtins.fromJSON (builtins.readFile ./wallpaper.json);
  resolve = spec: spec // { source = ./. + ("/" + spec.source); };
in {
  services.halmasuit.wallpaper = resolve wp // lib.optionalAttrs (wp.type == "video") (
    { cues = builtins.mapAttrs (_: resolve) wp.cues; }
    // lib.optionalAttrs (wp ? fallback) { fallback = ./. + ("/" + wp.fallback); }
  );
}
"#;

enum File {
    Text(String),
    Video(PathBuf),
    Image(PathBuf),
}

#[derive(Default)]
struct Plan {
    config: Value,
    files: BTreeMap<String, File>,
}

pub fn diagnostics(draft: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(error) = plan(draft, &mut errors) {
        errors.push(error.to_string());
    }
    errors
}

#[cfg(test)]
fn write(draft: &Value, dir: &Path) -> io::Result<Value> {
    write_cancellable(draft, dir, &AtomicBool::new(false))
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Studio export cancelled",
        ));
    }
    Ok(())
}

pub(super) fn copy_chunks(
    mut source: impl io::Read,
    mut dest: impl io::Write,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check(cancel)?;
        match source.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                check(cancel)?;
                dest.write_all(&buffer[..n])?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
fn write_cancellable(draft: &Value, dir: &Path, cancel: &AtomicBool) -> io::Result<Value> {
    let inputs = Inputs::for_export(draft, &mut Inputs::default())?;
    inputs.freeze(cancel)?;
    write_pinned(draft, dir, cancel, &inputs)
}

/// The worker validates shaders on its GL context before staging this draft.
pub(super) fn write_pinned(
    draft: &Value,
    dir: &Path,
    cancel: &AtomicBool,
    inputs: &Inputs,
) -> io::Result<Value> {
    check(cancel)?;
    inputs.verify()?;
    let mut errors = Vec::new();
    let plan = plan(draft, &mut errors)?;
    if !errors.is_empty() {
        return Err(io::Error::other(errors.join("; ")));
    }
    // Never merge with a previous export or follow destination symlinks.
    let parent = dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let output = tempfile::tempdir_in(parent)?;
    for (name, file) in &plan.files {
        check(cancel)?;
        let path = output.path().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut dest = fs::File::create_new(&path)?;
        match file {
            File::Text(text) => io::Write::write_all(&mut dest, text.as_bytes())?,
            File::Video(source) | File::Image(source) => {
                copy_chunks(inputs.reader(source)?, dest, cancel)?;
                if matches!(file, File::Image(_)) {
                    check(cancel)?;
                    // Decode the staged bytes with the wallpaper backend's
                    // format detection, independent of the input filename.
                    let image = image::load_from_memory(&fs::read(&path)?)
                        .map_err(|e| io::Error::other(format!("decode {name}: {e}")))?;
                    i32::try_from(image.width()).map_err(io::Error::other)?;
                    i32::try_from(image.height()).map_err(io::Error::other)?;
                }
            }
        }
    }
    fs::write(
        output.path().join("wallpaper.json"),
        serde_json::to_vec_pretty(&plan.config)?,
    )?;
    fs::write(output.path().join("default.nix"), MODULE)?;
    let report = json!({
        "backend":"halmasuit",
        "module":dir.join("default.nix"),
        "configuration":dir.join("wallpaper.json"),
        "type":plan.config["type"],
        "initrdAssets":plan.files.keys().collect::<Vec<_>>(),
        "nativeTurns":(plan.config["type"]=="hexrain").then(||native(draft)).transpose()?
    });
    // Commit in one step. A cancellation or failed rename leaves neither
    // an empty reservation nor a partially populated destination.
    inputs.verify()?;
    check(cancel)?;
    renameat2(
        AT_FDCWD,
        output.path(),
        AT_FDCWD,
        dir,
        RenameFlags::RENAME_NOREPLACE,
    )?;
    Ok(report)
}

fn plan(draft: &Value, errors: &mut Vec<String>) -> io::Result<Plan> {
    let Some(rows) = draft.get("phases") else {
        return hexrain(draft);
    };
    let rows = rows
        .as_array()
        .filter(|r| r.len() == PHASES.len())
        .ok_or_else(|| io::Error::other("expected seven Studio phases"))?;
    let kind = rows[0]["type"].as_str().unwrap_or_default();
    let id = rows[0]["source"].as_str().unwrap_or_default();
    let mut resolved = Vec::with_capacity(rows.len());
    let mut current = &rows[0];
    for (row, phase) in rows.iter().zip(PHASES) {
        if !row["cue"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(phase))
        {
            errors.push(format!("expected {phase} in storyboard order"));
        }
        // A hold preserves the running source, including a video's playback
        // position. The phase still fires its event for shader tracks.
        if row["type"] == "hold" {
            if resolved.is_empty() {
                errors.push("boot: cannot hold without a previous backdrop".into());
            }
            resolved.push(current);
            continue;
        }
        current = row;
        resolved.push(current);
        if row["type"] != kind || (kind != "video" && row["source"] != id) {
            errors.push(format!("{phase}: mixed backdrops require different sources; select one wallpaper or video cues"));
        }
        if !matches!(row["effect"].as_str(), Some("auto" | "cut")) {
            errors.push(format!(
                "{phase}: unsupported effect {} (only auto or cut)",
                row["effect"]
            ));
        }
    }
    if !errors.is_empty() {
        return Ok(Plan::default());
    }
    match (kind, id) {
        ("shader", "hexrain") => hexrain(draft),
        ("shader", _) => shader(draft, id),
        ("image" | "video", _) => media(draft, &resolved, kind, id),
        _ => Err(io::Error::other(format!(
            "unsupported wallpaper type {kind}"
        ))),
    }
}

fn edits(draft: &Value, id: &str, manifest: &Manifest) -> io::Result<Edits> {
    let edits = draft["controls"]
        .get(id)
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    manifest.validate(&edits)?;
    Ok(edits)
}

fn insert_target(targets: &mut Value, event: &str, target: Value, key: &str) -> io::Result<()> {
    if let Some(other) = targets.get(event) {
        // Studio validates numeric controls as f64. JSON distinguishes 1
        // from 1.0, but the track does not. Keep clip and native cues exact.
        if other == &target
            || (other["value"].is_number()
                && other["value"].as_f64() == target["value"].as_f64()
                && other["duration_ms"] == target["duration_ms"]
                && other["delay_ms"] == target["delay_ms"])
        {
            return Ok(());
        }
        return Err(io::Error::other(format!(
            "Desktop and Unlock share {event}; match {key} values, duration and delay"
        )));
    }
    targets[event] = target;
    Ok(())
}

fn track(
    manifest: &Manifest,
    edits: &Edits,
    key: &str,
    stage: bool,
    native: bool,
) -> io::Result<Value> {
    let control = manifest.control(key)?;
    let initial = edits.base.get(key).unwrap_or(&control.default);
    let mut targets = json!({});
    for (phase, event) in PHASES.into_iter().zip(EVENTS) {
        let ramp = edits.phases.get(phase).and_then(|p| p.get(key));
        // The native history leaves Boot running for an unbound disk
        // prompt. Unlock reuses the Desktop target for each unbound key.
        if native && ramp.is_none() && matches!(phase, "luks" | "unlock") {
            continue;
        }
        let target = if let Some(r) = ramp {
            if r.easing != "linear" {
                return Err(io::Error::other(format!(
                    "{phase}.{key}: {} easing unsupported; choose linear",
                    r.easing
                )));
            }
            json!({"value":r.value,"delay_ms":r.delay_ms,"duration_ms":r.duration_ms})
        } else if stage {
            // The native stage turns at a constant speed from the live
            // angle. Do not replace it with a fixed-duration storyboard.
            Value::Null
        } else {
            let value = control
                .phase_defaults
                .as_ref()
                .and_then(|p| p.get(phase))
                .unwrap_or(initial);
            json!({"value":value,"delay_ms":0,"duration_ms":0})
        };
        insert_target(&mut targets, event, target, key)?;
    }
    targets
        .as_object_mut()
        .expect("target map")
        .retain(|_, v| !v.is_null());
    Ok(json!({"kind":"event_track","initial":initial,"targets":targets}))
}

fn custom(draft: &Value, id: &str, source: &str) -> io::Result<Value> {
    let raw = &draft["assets"][id]["manifest"];
    if raw.is_null() {
        if let Some(data) = draft["controls"].get(id) {
            let e: Edits = serde_json::from_value(data.clone())?;
            if !e.base.is_empty() || e.phases.values().any(|p| !p.is_empty()) {
                return Err(io::Error::other("shader edits require a controls manifest"));
            }
        }
        return Ok(json!({}));
    }
    let manifest: Manifest = serde_json::from_value(raw.clone())?;
    let edits = edits(draft, id, &manifest)?;
    let declarations = super::project::declarations(source);
    let mut uniforms = json!({});
    for (key, c) in &manifest.controls {
        let name = c
            .binding
            .strip_prefix("uniform.")
            .ok_or_else(|| io::Error::other(format!("{key}: expected uniform.NAME")))?;
        let ty = match c.kind.as_str() {
            "integer" => "int",
            "float" => "float",
            "color" => "vec3",
            _ => return Err(io::Error::other(format!("{key}: unsupported control type"))),
        };
        if name.is_empty()
            || !name
                .bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
            || uniforms.get(name).is_some()
            || matches!(
                name,
                "iTime"
                    | "iResolution"
                    | "iFrame"
                    | "iMouse"
                    | "iTimeDelta"
                    | "halmasuitOrigin"
                    | "_type"
            )
            || name.starts_with("gl_")
            || !declarations
                .iter()
                .any(|(kind, key)| kind == ty && key == name)
        {
            return Err(io::Error::other(format!(
                "{key}: expected unique uniform {ty} {name}"
            )));
        }
        if !c.valid(&c.default)
            || c.phase_defaults.as_ref().is_some_and(|p| {
                p.iter()
                    .any(|(k, v)| !PHASES.contains(&k.as_str()) || !c.valid(v))
            })
        {
            return Err(io::Error::other(format!("{key}: invalid manifest default")));
        }
        let animated = c.phase_defaults.as_ref().is_some_and(|p| !p.is_empty())
            || edits.phases.values().any(|p| p.contains_key(key));
        uniforms[name] = if animated {
            if ty != "float" {
                return Err(io::Error::other(format!(
                    "{key}: only float uniforms support event tracks"
                )));
            }
            track(
                &manifest,
                &edits,
                key,
                false,
                super::journey::inherits(draft),
            )?
        } else {
            let value = edits.base.get(key).unwrap_or(&c.default);
            let data = match ty {
                "vec3" => {
                    let hex = value
                        .as_str()
                        .ok_or_else(|| io::Error::other("expected color"))?;
                    let channels = [1, 3, 5].map(|i| {
                        f64::from(u8::from_str_radix(&hex[i..i + 2], 16).expect("validated color"))
                            / 255.
                    });
                    json!(channels)
                }
                "int" => json!(
                    value
                        .as_f64()
                        .ok_or_else(|| io::Error::other("expected integer"))?
                        .to_string()
                        .parse::<i32>()
                        .map_err(io::Error::other)?
                ),
                _ => value.clone(),
            };
            json!({"kind":"static","value":{"type":ty,"value":data}})
        };
    }
    Ok(uniforms)
}

fn shader(draft: &Value, id: &str) -> io::Result<Plan> {
    let asset = &draft["assets"][id];
    let preset = matches!(id, "hanami" | "horizon");
    if !preset && asset["type"] != "shader" {
        return Err(io::Error::other(format!("missing shader asset {id}")));
    }
    let dir = super::project::preset_dir(id);
    let source = if let Some(text) = asset["text"].as_str() {
        text.to_owned()
    } else if preset {
        fs::read_to_string(dir.join("main.glsl"))?
    } else {
        return Err(io::Error::other(format!("missing shader text for {id}")));
    };
    if source.trim().is_empty() {
        return Err(io::Error::other("empty shader"));
    }
    let uniforms = if preset {
        if draft["controls"].get(id).is_some_and(|e| {
            ["phases", "base"]
                .iter()
                .any(|k| e[k].as_object().is_some_and(|o| !o.is_empty()))
        }) {
            return Err(io::Error::other(
                "preset shader requires its original event tracks",
            ));
        }
        let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
        config["uniforms"].clone()
    } else {
        custom(draft, id, &source)?
    };
    Ok(Plan {
        config: json!({"type":"shader","source":"main.glsl","uniforms":uniforms}),
        files: BTreeMap::from([("main.glsl".into(), File::Text(source))]),
    })
}

use super::project::PASSES;

pub(super) fn native(draft: &Value) -> io::Result<bool> {
    draft.get("nativeTurns").map_or(Ok(true), |v| {
        v.as_bool()
            .ok_or_else(|| io::Error::other("nativeTurns must be boolean"))
    })
}

pub(super) fn bundle(native: bool) -> PathBuf {
    let (var, built, result) = if native {
        (
            "HALMASUIT_STUDIO_HEXRAIN",
            option_env!("HALMASUIT_STUDIO_HEXRAIN"),
            "result-native",
        )
    } else {
        (
            "HALMASUIT_STUDIO_HEXRAIN_SCALED",
            option_env!("HALMASUIT_STUDIO_HEXRAIN_SCALED"),
            "result-scaled",
        )
    };
    if let Some(path) = std::env::var_os(var) {
        return path.into();
    }
    if let Some(path) = built {
        return path.into();
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join(result);
    if path.is_dir() {
        return path;
    }
    // A source checkout may point the generic variable at either bundle.
    // The worker checks the active color pass uniforms against the render mode.
    std::env::var_os("HALMASUIT_STUDIO_HEXRAIN").map_or_else(|| root.join("result"), PathBuf::from)
}

fn earliest_imported_prompt(draft: &Value) -> Option<f64> {
    let Some(paths) = draft["journeys"]["paths"].as_array() else {
        return Some(super::story::Schedule::read(&draft["phases"]).start(1));
    };
    // History::mark_imported validates the prefix in storyboard order.
    // A fork retaining only Boot has no imported prompt.
    paths
        .iter()
        .filter(|path| path["legacy_count"].as_u64().unwrap_or(0) >= 2)
        .filter_map(|path| path["events"][1]["ms"].as_f64())
        .reduce(f64::min)
}

fn hexrain(draft: &Value) -> io::Result<Plan> {
    let manifest: Manifest = serde_json::from_str(MANIFEST)?;
    let edits = edits(draft, "hexrain", &manifest)?;
    for (phase, targets) in &edits.phases {
        if let Some(key) = targets.keys().find(|k| *k != "stage") {
            return Err(io::Error::other(format!(
                "{phase}.{key}: Hexrain supports phase edits only on stage"
            )));
        }
    }
    let stage = track(
        &manifest,
        &edits,
        "stage",
        true,
        super::journey::inherits(draft),
    )?;
    // Native Boot travels one stage every three seconds. After it
    // reaches 1, a delayed ramp to 1 cannot change the trajectory.
    let initial = stage["initial"]
        .as_f64()
        .ok_or_else(|| io::Error::other("expected numeric initial stage"))?;
    let native_end_ms = super::story::turn_ms(initial, 1., false)?;
    // LuksPromptShown is an event, not a visual Phase. Without an explicit
    // target Motion::cue leaves Boot running, while Studio turns back to 1.
    if let Some(prompt_ms) = earliest_imported_prompt(draft)
        && let Some(boot) = edits.phases.get("boot").and_then(|p| p.get("stage"))
        && !edits
            .phases
            .get("luks")
            .is_some_and(|p| p.contains_key("stage"))
        && (boot.value.as_f64() != Some(1.)
            || (f64::from(boot.delay_ms) < native_end_ms
                && f64::from(boot.delay_ms + boot.duration_ms) > prompt_ms))
    {
        return Err(io::Error::other(
            "Edited Boot stage may continue through LUKS. Set an explicit LUKS stage target or restore native Boot.",
        ));
    }
    let scene = manifest.scene(&manifest.resolve(&edits, None))?;
    let mut plan = Plan {
        config: json!({"type":"hexrain","source":"hexrain","uniforms":{"stage":stage}}),
        ..Plan::default()
    };
    plan.files.insert(
        "hexrain/scene.json".into(),
        File::Text(serde_json::to_string_pretty(&scene)?),
    );
    let native = native(draft)?;
    let dir = bundle(native);
    let edited = super::project::hexrain_files(&draft["assets"]["hexrain"])?;
    for name in PASSES {
        let source = if let Some(text) = edited.get(name) {
            text.as_str()
                .ok_or_else(|| io::Error::other("expected pass text"))?
                .to_owned()
        } else {
            fs::read_to_string(dir.join(name)).map_err(|e| {
                io::Error::other(format!(
                    "missing Hexrain pass {name} in {}: {e}",
                    dir.display()
                ))
            })?
        };
        if source.trim().is_empty() {
            return Err(io::Error::other(format!(
                "check {name} and the selected Hexrain bundle for nativeTurns={native}"
            )));
        }
        plan.files
            .insert(format!("hexrain/{name}"), File::Text(source));
    }
    Ok(plan)
}

fn media_path<'a>(draft: &'a Value, id: &str, kind: &str) -> io::Result<&'a Path> {
    let asset = &draft["assets"][id];
    asset["path"]
        .as_str()
        .map(Path::new)
        .filter(|p| asset["type"] == kind && p.is_absolute() && p.is_file())
        .ok_or_else(|| io::Error::other(format!("missing {kind} asset {id}")))
}

fn media(draft: &Value, rows: &[&Value], kind: &str, id: &str) -> io::Result<Plan> {
    if kind == "image" {
        let file = media_path(draft, id, kind)?;
        return Ok(Plan {
            config: json!({"type":"image","source":"image.png"}),
            files: BTreeMap::from([("image.png".into(), File::Image(file.into()))]),
        });
    }
    let mut plan = Plan::default();
    let mut names = BTreeMap::new();
    let mut cues = json!({});
    let mut previous = None;
    let first = &draft["assets"][id];
    for (row, event) in rows.iter().zip(EVENTS) {
        let key = row["source"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing video id"))?;
        let asset = &draft["assets"][key];
        if asset["fallback"] != first["fallback"] {
            return Err(io::Error::other(
                "video clips share a single fallback image",
            ));
        }
        let path = media_path(draft, key, kind)?;
        let index = names.len();
        let name = names
            .entry(key)
            .or_insert_with(|| format!("clip-{index}.mp4"));
        plan.files.insert(name.clone(), File::Video(path.into()));
        let repeat = super::project::clip_loop(asset)?;
        let clip = json!({"source":name,"loop":repeat});
        if previous.is_none() {
            plan.config = clip.clone();
        } else {
            // Greeter can also follow Boot directly (no LUKS), logout,
            // or a lost locked session. A hold never requests a switch.
            let restore_greeter = event == Phase::Greeter.name()
                && draft["phases"][2]["type"] != "hold"
                && [0, 3, 4].iter().any(|&i| rows[i]["source"] != key);
            let target = if previous.as_ref() == Some(&clip) && !restore_greeter {
                Value::Null
            } else {
                let mut target = json!({"source":name,"loop":repeat,"delay_ms":0});
                if event == Phase::Greeter.name() {
                    // The decoder knows which predecessor actually ran.
                    target["continue_if_current"] = json!(true);
                }
                target
            };
            insert_target(&mut cues, event, target, "clip switch")?;
        }
        previous = Some(clip);
    }
    // Both holds omit the shared event, even when Lock changed the running clip.
    let both_hold = [3, 5]
        .into_iter()
        .all(|i| draft["phases"][i]["type"] == "hold");
    if !both_hold && rows[3]["source"] != rows[5]["source"] {
        return Err(io::Error::other("Desktop and Unlock share a video event"));
    }
    cues.as_object_mut()
        .expect("cue map")
        .retain(|_, v| !v.is_null());
    plan.config["type"] = json!("video");
    plan.config["cues"] = cues;
    if !first["fallback"].is_null() {
        let key = first["fallback"]
            .as_str()
            .ok_or_else(|| io::Error::other("expected fallback image id"))?;
        plan.files.insert(
            "fallback.png".into(),
            File::Image(media_path(draft, key, "image")?.into()),
        );
        plan.config["fallback"] = json!("fallback.png");
    }
    Ok(plan)
}
