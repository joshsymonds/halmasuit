//! Reuse the offline inspector's storage units, timing and inheritance rules.
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::{Value, json};

use super::super::{Edits, MANIFEST, Manifest, check_phase};

// Preserve declaration order and duplicates for validation and export.
pub fn declarations(source: &str) -> Vec<(String, String)> {
    // Tokenize declarations without comments.
    let mut words = Vec::new();
    let mut rest = source;
    while let Some(first) = rest.as_bytes().first() {
        if let Some(line) = rest.strip_prefix("//") {
            rest = line.split_once('\n').map_or("", |(_, tail)| tail);
        } else if let Some(block) = rest.strip_prefix("/*") {
            rest = block.split_once("*/").map_or("", |(_, tail)| tail);
        } else if first.is_ascii_alphanumeric() || *first == b'_' {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            words.push(&rest[..end]);
            rest = &rest[end..];
        } else {
            let (token, tail) = rest.split_at(rest.chars().next().unwrap().len_utf8());
            if !first.is_ascii_whitespace() {
                words.push(token);
            }
            rest = tail;
        }
    }
    let mut uniforms = Vec::new();
    for stmt in words.split_inclusive(|w| *w == ";") {
        let Some(i) = stmt.iter().position(|s| *s == "uniform") else {
            continue;
        };
        let (["highp" | "mediump" | "lowp", kind, names @ .., ";"] | [kind, names @ .., ";"]) =
            &stmt[i + 1..]
        else {
            continue;
        };
        // Require a complete list of plain names before accepting any binding.
        let fields = names.split(|w| *w == ",");
        if fields.clone().all(|field| {
            matches!(field, [name] if name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()))
        }) {
            uniforms.extend(fields.map(|field| ((*kind).to_owned(), field[0].to_owned())));
        }
    }
    uniforms
}

fn check_custom(raw: &Value, source: Option<&str>) -> io::Result<()> {
    let spec: Manifest = serde_json::from_value(raw.clone())?;
    let timing = &spec.transition;
    let default = &timing.default;
    if raw["version"] != 1
        || timing.max_ms > 60000
        || default.delay_ms > timing.max_ms
        || default.duration_ms > timing.max_ms
        || !timing.easings.contains(&default.easing)
        || timing
            .easings
            .iter()
            .any(|e| !matches!(e.as_str(), "linear" | "smoothstep"))
    {
        return Err(io::Error::other(
            "invalid controls version or transition defaults",
        ));
    }
    let uniforms = source.map(super::declarations);
    let mut used = BTreeSet::new();
    for (key, c) in &spec.controls {
        let invalid =
            || io::Error::other(format!("invalid control {key} or binding {}", c.binding));
        let name = c.binding.strip_prefix("uniform.").ok_or_else(invalid)?;
        let kind = match c.kind.as_str() {
            "integer" => "int",
            "float" => "float",
            "color" => "vec3",
            _ => return Err(invalid()),
        };
        // A missing linked shader still has a manifest and possibly edits.
        // Only matching the declarations must wait for relink.
        if let Some(uniforms) = &uniforms {
            let mut matches = uniforms.iter().filter(|(_, declared)| declared == name);
            if matches.next().is_none_or(|(ty, _)| ty != kind) || matches.next().is_some() {
                return Err(invalid());
            }
        }
        if key.is_empty()
            || !c.valid(&c.default)
            || !name.starts_with(|ch: char| ch == '_' || ch.is_ascii_alphabetic())
            || !name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            || name.starts_with("gl_")
            || matches!(
                name,
                "iTime"
                    | "iTimeDelta"
                    | "iFrame"
                    | "iMouse"
                    | "iResolution"
                    | "halmasuitOrigin"
                    | "_type"
            )
            || !used.insert(name)
            || (kind != "vec3" && !c.step.is_some_and(|s| s > 0.0))
        {
            return Err(invalid());
        }
        if kind == "int"
            && [c.min, c.max, c.step]
                .into_iter()
                .flatten()
                .any(|n| n.fract() != 0.0 || n < f64::from(i32::MIN) || n > f64::from(i32::MAX))
        {
            return Err(invalid());
        }
        if kind == "float"
            && [c.min, c.max]
                .into_iter()
                .flatten()
                .any(|v| v.abs() > f64::from(f32::MAX))
        {
            return Err(invalid());
        }
        if let Some(values) = &c.phase_defaults {
            for (phase, value) in values {
                check_phase(phase)?;
                if !c.animatable || !c.valid(value) {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

pub fn describe(draft: &Value, id: &str) -> io::Result<Value> {
    if id == "hexrain" {
        return Ok(serde_json::from_str(MANIFEST)?);
    }
    let asset = &draft["assets"][id];
    let raw = &asset["manifest"];
    if asset["type"] != "shader" || !raw.is_object() {
        return Err(io::Error::other(format!("no controls for {id}")));
    }
    let missing = asset.get("text").is_none() && asset["path"].is_string();
    check_custom(
        raw,
        (!missing).then(|| asset["text"].as_str().unwrap_or_default()),
    )?;
    Ok(raw.clone())
}

pub(super) fn validate(draft: &Value) -> io::Result<()> {
    let controls = draft["controls"]
        .as_object()
        .ok_or_else(|| io::Error::other("invalid controls"))?;
    for (id, data) in controls {
        let manifest: Manifest = serde_json::from_value(describe(draft, id)?)?;
        manifest.validate(&serde_json::from_value(data.clone())?)?;
    }
    Ok(())
}

fn timing(cmd: &Value) -> io::Result<BTreeMap<&'static str, String>> {
    let mut flags = BTreeMap::new();
    for (key, flag) in [
        ("duration_ms", "--duration-ms"),
        ("delay_ms", "--delay-ms"),
        ("easing", "--easing"),
    ] {
        if let Some(value) = cmd.get(key).filter(|v| !v.is_null()) {
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return Err(io::Error::other(format!("invalid {key}"))),
            };
            flags.insert(flag, text);
        }
    }
    Ok(flags)
}

pub fn edit(draft: &mut Value, id: &str, cmd: &Value) -> io::Result<Value> {
    if !draft["controls"].is_object() {
        return Err(io::Error::other("invalid controls"));
    }
    let spec: Manifest = serde_json::from_value(describe(draft, id)?)?;
    let key = cmd["key"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing control key"))?;
    let control = spec.control(key)?;
    let mut edits: Edits = draft["controls"]
        .get(id)
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    let phase = match &cmd["phase"] {
        Value::Null => None,
        Value::String(p) => {
            check_phase(p)?;
            Some(p.as_str())
        }
        _ => return Err(io::Error::other("invalid phase")),
    };
    let flags = timing(cmd)?;
    if !flags.is_empty() && (phase.is_none() || cmd["op"] != "set") {
        return Err(io::Error::other("timing requires a phase target"));
    }
    match cmd["op"].as_str() {
        Some("get") => {}
        Some("reset") => {
            if let Some(p) = phase {
                if let Some(map) = edits.phases.get_mut(p) {
                    map.remove(key);
                    if map.is_empty() {
                        edits.phases.remove(p);
                    }
                }
            } else {
                edits.base.remove(key);
            }
        }
        Some("set") => {
            let value = match &cmd["value"] {
                Value::String(raw) => control.parse(raw)?,
                value => value.clone(),
            };
            if let Some(p) = phase {
                let mut args = flags.iter().map(|(&k, v)| (k, v.as_str())).collect();
                spec.set_target(&mut edits, p, key, value, &mut args)?;
            } else {
                edits.base.insert(key.to_owned(), value);
            }
        }
        _ => return Err(io::Error::other("expected set, get or reset")),
    }
    spec.validate(&edits)?;
    let value = &spec.resolve(&edits, phase)[key];
    let target = phase.and_then(|p| edits.phases.get(p)?.get(key));
    if cmd["op"] != "get" {
        draft["controls"][id] = serde_json::to_value(&edits)?;
    }
    Ok(json!({"key":key,"phase":phase,"value":value,"unit":control.unit,"target":target}))
}

#[cfg(test)]
fn speed_manifest() -> Value {
    json!({
        "version": 1,
        "transition": {
            "default": {"duration_ms": 400, "delay_ms": 0, "easing": "linear"},
            "max_ms": 5000, "easings": ["linear"]
        },
        "controls": {"speed": {
            "binding": "uniform.iChannelGain", "type": "float", "default": 1.29,
            "min": 0, "max": 10, "step": 0.1, "animatable": true
        }}
    })
}

#[test]
fn custom_float_must_fit_the_uniform_but_its_span_can_be_wider() {
    let mut manifest = speed_manifest();
    let source = "uniform float iChannelGain;";
    manifest["controls"]["speed"]["min"] = json!(-2e38);
    manifest["controls"]["speed"]["max"] = json!(2e38);
    assert!(check_custom(&manifest, Some(source)).is_ok());
    manifest["controls"]["speed"]["max"] = json!(4e38);
    assert!(check_custom(&manifest, Some(source)).is_err());
}

#[test]
fn binding_requires_one_complete_uniform_declaration() {
    let mut manifest = speed_manifest();
    manifest["controls"]["speed"]["binding"] = json!("uniform.gain");
    assert!(check_custom(&manifest, Some("uniform /* // */ highp float gain;")).is_ok());
    for source in [
        "uniform float gain",
        "uniform float gain; uniform int gain;",
        "uniform float gain; uniform float gain;",
    ] {
        assert!(check_custom(&manifest, Some(source)).is_err(), "{source}");
    }
}

#[test]
fn channel_prefix_and_url_in_comment_are_legal() {
    let source = "/* https://example.org */\nuniform float iChannelGain;";
    assert_eq!(
        declarations(source),
        [("float".into(), "iChannelGain".into())]
    );
    assert!(check_custom(&speed_manifest(), Some(source)).is_ok());
}

#[test]
fn describe_checks_each_uniform_in_a_shared_declaration() {
    let mut manifest = speed_manifest();
    manifest["controls"]["speed"]["binding"] = json!("uniform.uSpeed");
    manifest["controls"]["gain"] = manifest["controls"]["speed"].clone();
    manifest["controls"]["gain"]["binding"] = json!("uniform.uGain");
    let describe_source = |source: &str| {
        let draft = json!({"assets":{"local":{"type":"shader","manifest":manifest,"text":source}}});
        describe(&draft, "local")
    };
    for source in [
        "uniform float uSpeed, uGain;",
        "uniform highp float uSpeed /* , ignored */, uGain;",
    ] {
        assert_eq!(describe_source(source).unwrap(), manifest);
    }
    for source in [
        "uniform float uSpeed, uGain",
        "uniform float uSpeed, uGain, uSpeed;",
        "uniform float uSpeed, uGain; uniform float uGain;",
        "uniform float uSpeed; uniform int other, uGain;",
        "uniform float uSpeed, uGain[2];",
        "uniform float uSpeed,, uGain;",
    ] {
        assert!(describe_source(source).is_err(), "{source}");
    }
}
