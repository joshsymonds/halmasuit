//! Portable version-one Studio drafts. Keep extension fields in the original JSON.
mod parameters;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::PHASES;
pub use parameters::{declarations, describe, edit};

#[cfg(test)]
pub(super) fn custom_example(lang: &str) -> &'static str {
    let doc = include_str!("../../../../../design/studio/custom.md");
    doc.split_once(&format!("```{lang}\n"))
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}

const CUES: [&str; 7] = [
    "Boot", "LUKS", "Greeter", "Desktop", "Lock", "Unlock", "Shutdown",
];
const BUILTINS: [&str; 3] = ["hexrain", "hanami", "horizon"];

pub(super) fn preset_dir(id: &str) -> PathBuf {
    std::env::var_os("HALMASUIT_STUDIO_BACKDROPS")
        .map(PathBuf::from)
        .or_else(|| option_env!("HALMASUIT_STUDIO_BACKDROPS").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../backdrops"))
        .join(id)
}

pub(super) const PASSES: [&str; 5] = [
    "chrome_hexrain.frag",
    "chrome_hexrain_cells.frag",
    "chrome_hexrain_light.frag",
    "chrome_hexrain_scatter.frag",
    "chrome_hexrain_desktop.frag",
];

pub(super) fn hexrain_files(asset: &Value) -> io::Result<&Value> {
    if !asset["text"].is_null() {
        return Err(io::Error::other(
            "assets.hexrain.text is ambiguous. Put each pass in assets.hexrain.files",
        ));
    }
    if let Some(files) = asset.get("files") {
        for (name, text) in files
            .as_object()
            .ok_or_else(|| io::Error::other("expected Hexrain pass map"))?
        {
            if !PASSES.contains(&name.as_str()) || !text.is_string() {
                return Err(io::Error::other(format!(
                    "expected only compiled Hexrain passes with text, invalid pass {name}"
                )));
            }
        }
    }
    Ok(&asset["files"])
}

pub struct Project {
    pub draft: Value,
    saved: Option<(PathBuf, Vec<u8>)>,
}

fn defaults() -> Value {
    let phases = CUES.map(|cue| json!({"cue":cue,"type":"shader","source":"hexrain","effect":"auto","ms":800,"a":"#152f59","b":"#f5ad63"}));
    json!({"format":"halmasuit-studio-draft","version":1,"nativeTurns":true,"phases":phases,
        "assets":{},"controls":{"hexrain":{"base":{},"phases":{}}}})
}

fn utf8(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("Studio paths must be UTF-8"))
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other("expected a file path"))
}

// Strip only the common prefix. Do not canonicalize assets: a missing file
// or an atomically replaced symlink must remain relinkable.
fn relative(base: &Path, path: &Path) -> PathBuf {
    let common = base
        .components()
        .zip(path.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result: PathBuf = base.components().skip(common).map(|_| "..").collect();
    result.extend(path.components().skip(common));
    result
}

fn paths(draft: &mut Value, base: &Path, saving: bool) -> io::Result<()> {
    let assets = draft["assets"]
        .as_object_mut()
        .ok_or_else(|| io::Error::other("invalid assets"))?;
    for asset in assets.values_mut() {
        if let Some(raw) = asset["path"].as_str().filter(|p| !p.is_empty()) {
            let path = base.join(raw);
            let path = if saving { relative(base, &path) } else { path };
            asset["path"] = json!(utf8(&path)?);
            if !saving
                && asset["type"] == "shader"
                && asset.get("text").is_none()
                && path.try_exists()?
            {
                if asset["manifest"].is_null() {
                    load_shader(asset, &path)?;
                } else {
                    asset["text"] = json!(fs::read_to_string(&path)?);
                }
            }
        }
    }
    Ok(())
}

impl Project {
    pub fn open(path: Option<&Path>) -> io::Result<Self> {
        let mut project = Self {
            draft: defaults(),
            saved: None,
        };
        let Some(path) = path else { return Ok(project) };
        if shader_path(path) {
            let id = import(&mut project.draft, path, "shader")?;
            for index in 0..PHASES.len() {
                project.draft["phases"][index]["source"] = json!(id);
            }
            return Ok(project);
        }
        let path = path.canonicalize()?;
        let bytes = fs::read(&path)?;
        let mut draft: Value = serde_json::from_slice(&bytes)?;
        if draft["format"] != "halmasuit-studio-draft" || draft["version"] != 1 {
            return Err(io::Error::other("unsupported Studio draft"));
        }
        for field in ["phases", "nativeTurns", "assets", "controls"] {
            if draft.get(field).is_none() {
                draft[field] = project.draft[field].take();
            }
        }
        if draft["controls"].is_object() && draft["controls"].get("hexrain").is_none() {
            draft["controls"]["hexrain"] = json!({"base":{},"phases":{}});
        }
        // Browser demo media is not bundled. Keep its IDs as unlinked assets.
        for (id, kind, name) in [
            ("alpine", "image", "Sunrise"),
            ("petals", "video", "Cherry tree"),
        ] {
            if draft["assets"].is_object()
                && draft["assets"].get(id).is_none()
                && draft["phases"]
                    .as_array()
                    .is_some_and(|phases| phases.iter().any(|p| p["source"] == id))
            {
                draft["assets"][id] = json!({"type":kind,"name":name});
            }
        }
        paths(&mut draft, parent(&path)?, false)?;
        validate(&draft)?;
        Ok(Self {
            draft,
            saved: Some((path, bytes)),
        })
    }

    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        validate(&self.draft)?;
        let path = destination(path)?;
        let base = parent(&path)?;
        let mut draft = self.draft.clone();
        paths(&mut draft, base, true)?;
        let original = self
            .saved
            .as_ref()
            .filter(|(saved, _)| saved == &path)
            .map(|(_, bytes)| bytes.as_slice());
        let bytes = persist(&path, &draft, original)?;
        self.saved = Some((path, bytes));
        Ok(())
    }
}

fn shader_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("glsl"))
}

pub(super) fn destination(path: &Path) -> io::Result<PathBuf> {
    let resolved = if path.try_exists()? {
        path.canonicalize()?
    } else {
        let path = std::path::absolute(path)?;
        parent(&path)?.canonicalize()?.join(
            path.file_name()
                .ok_or_else(|| io::Error::other("missing filename"))?,
        )
    };
    if shader_path(path) || shader_path(&resolved) {
        return Err(io::Error::other(
            "choose a JSON draft path instead of a GLSL shader",
        ));
    }
    Ok(resolved)
}

pub(super) fn persist(path: &Path, draft: &Value, original: Option<&[u8]>) -> io::Result<Vec<u8>> {
    let base = parent(path)?;
    let mut bytes = serde_json::to_vec_pretty(draft)?;
    bytes.push(b'\n');
    let mut temp = tempfile::NamedTempFile::new_in(base)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    // The directory remains stable across atomic replacement. Both Studio
    // writers hold its advisory lock from the snapshot check through rename.
    let directory = fs::File::open(base)?;
    // Saving runs on the window thread. Let the caller retry a busy directory.
    directory.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "draft directory is busy, retry saving",
        ),
        fs::TryLockError::Error(error) => error,
    })?;
    if let Some(original) = original {
        if fs::read(path)? != original {
            return Err(io::Error::other(
                "draft changed on disk, reload or save to a new path",
            ));
        }
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(bytes)
}

fn load_shader(asset: &mut Value, path: &Path) -> io::Result<()> {
    let text = fs::read_to_string(path)?;
    // main.glsl is the explicit manifest entry point. Other files opt in
    // by declaring uniforms. A bound shader stays bound across reloads,
    // even when an edit removes all of its declarations.
    let standalone = asset["manifest"].is_null()
        && path.file_name().is_some_and(|name| name != "main.glsl")
        && path.with_file_name("controls.json").is_file()
        && declarations(&text).is_empty();
    let manifest = if standalone {
        Value::Null
    } else {
        shader_manifest(path, &asset["manifest"])?
    };
    asset["text"] = json!(text);
    asset["manifest"] = manifest;
    Ok(())
}

fn shader_manifest(path: &Path, embedded: &Value) -> io::Result<Value> {
    match fs::read(path.with_file_name("controls.json")) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            if !value.is_object() {
                return Err(io::Error::other("expected a controls.json object"));
            }
            Ok(value)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(embedded.clone()),
        Err(e) => Err(e),
    }
}

pub fn import(draft: &mut Value, path: &Path, kind: &str) -> io::Result<String> {
    if !matches!(kind, "shader" | "image" | "video") || !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("expected a shader, image or video file"));
    }
    let path = std::path::absolute(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("invalid filename"))?;
    let mut asset = json!({"name":name,"path":utf8(&path)?,"type":kind});
    if kind == "shader" {
        load_shader(&mut asset, &path)?;
    }
    let mut n = 1;
    while draft["assets"].get(format!("file-{n}")).is_some() {
        n += 1;
    }
    let id = format!("file-{n}");
    install(draft, &id, asset)?;
    Ok(id)
}

fn install(draft: &mut Value, id: &str, asset: Value) -> io::Result<()> {
    if !draft["assets"].is_object() {
        return Err(io::Error::other("invalid assets"));
    }
    let mut next = draft.clone();
    next["assets"][id] = asset;
    validate(&next)?;
    *draft = next;
    Ok(())
}

pub fn reload(draft: &mut Value, id: &str) -> io::Result<()> {
    let mut asset = draft["assets"][id].clone();
    let path = PathBuf::from(
        asset["path"]
            .as_str()
            .ok_or_else(|| io::Error::other("relink this asset first"))?,
    );
    if asset["type"] == "shader" {
        load_shader(&mut asset, &path)?;
    } else {
        fs::File::open(&path)?;
    }
    install(draft, id, asset)
}

fn color(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|s| s.strip_prefix('#'))
        .is_some_and(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn valid_source(draft: &Value, phase: &Value, index: usize) -> bool {
    let Some(kind) = phase["type"].as_str() else {
        return false;
    };
    match kind {
        "solid" | "gradient" => true,
        "hold" => index != 0,
        "shader" | "image" | "video" => phase["source"].as_str().is_some_and(|id| {
            if BUILTINS.contains(&id) {
                kind == "shader"
            } else {
                draft["assets"][id]["type"] == kind
            }
        }),
        _ => false,
    }
}

pub fn clip_loop(asset: &Value) -> io::Result<bool> {
    asset
        .get("loop")
        .or_else(|| asset.get("repeat"))
        .map_or(Ok(true), |v| {
            v.as_bool()
                .ok_or_else(|| io::Error::other("expected a boolean video loop"))
        })
}

pub fn validate(draft: &Value) -> io::Result<()> {
    if draft["format"] != "halmasuit-studio-draft"
        || draft["version"] != 1
        || !draft["nativeTurns"].is_boolean()
        || draft["phases"].as_array().map(Vec::len) != Some(PHASES.len())
    {
        return Err(io::Error::other("invalid Studio draft header or phases"));
    }
    super::journey::validate(draft)?;
    let schedule = super::story::Schedule::read(&draft["phases"]);
    if schedule.0[0] != 0
        || schedule
            .0
            .windows(2)
            .any(|w| w[1].saturating_sub(w[0]) < super::story::MIN_MS)
    {
        return Err(io::Error::other(
            "Start Boot at zero and leave at least one second per cue",
        ));
    }
    for (i, cue) in CUES.iter().enumerate() {
        let p = &draft["phases"][i];
        if p.get("start_ms")
            .is_some_and(|v| v.as_u64() != Some(u64::from(schedule.0[i])))
            || p.get("chrome").is_some_and(|v| {
                !(v == "on" || (v == "failure" && matches!(PHASES[i], "luks" | "greeter" | "lock")))
            })
        {
            return Err(io::Error::other(format!(
                "invalid Studio preview for {cue}"
            )));
        }
        if p["cue"] != *cue
            || !valid_source(draft, p, i)
            || !matches!(
                p["effect"].as_str(),
                Some("auto" | "cut" | "crossfade" | "wipe" | "dip")
            )
            || p["ms"].as_u64().is_none_or(|ms| ms > 60_000)
            || !color(&p["a"])
            || !color(&p["b"])
        {
            return Err(io::Error::other(format!("invalid backdrop for {cue}")));
        }
    }
    let assets = draft["assets"]
        .as_object()
        .ok_or_else(|| io::Error::other("invalid assets"))?;
    for (id, a) in assets {
        if id == "hexrain" {
            hexrain_files(a)?;
        }
        if id.is_empty()
            || (BUILTINS.contains(&id.as_str())
                && (a["type"] != "shader" || !a["path"].is_null() || !a["manifest"].is_null()))
            || !a["name"].is_string()
            || !matches!(a["type"].as_str(), Some("image" | "video" | "shader"))
            || !(a["path"].is_null()
                || a["path"]
                    .as_str()
                    .is_some_and(|p| Path::new(p).is_absolute()))
            || !(a["text"].is_null() || a["text"].is_string())
        {
            return Err(io::Error::other(format!("invalid asset {id}")));
        }
        if !a["manifest"].is_null() {
            describe(draft, id)?;
        }
    }
    parameters::validate(draft)
}

#[test]
fn draft_cannot_be_saved_as_shader() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let shader = dir.path().join("source.GLSL");
    assert!(Project::open(None)?.save(&shader).is_err());
    assert!(!shader.exists());
    Ok(())
}

#[test]
fn malformed_hexrain_passes_are_rejected_before_editing() {
    let mut draft = defaults();
    for files in [
        json!([]),
        json!("text"),
        json!({"unknown.frag":"source"}),
        json!({"chrome_hexrain.frag":42}),
    ] {
        draft["assets"]["hexrain"] = json!({"type":"shader","name":"hexrain","files":files});
        assert!(validate(&draft).is_err(), "{files}");
    }
}

#[test]
fn concurrent_writers_cannot_both_replace_one_snapshot() -> io::Result<()> {
    use std::sync::Barrier;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("scene.json");
    let original = b"{}";
    fs::write(&file, original)?;
    let start = Barrier::new(2);
    let write = |value| {
        start.wait();
        persist(&file, &json!({"value":value}), Some(original))
    };
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(|| write(1));
        (write(2), other.join().unwrap())
    });
    assert_ne!(first.is_ok(), second.is_ok());
    assert_eq!(fs::read(file)?, first.or(second)?);
    Ok(())
}
