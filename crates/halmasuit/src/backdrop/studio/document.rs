//! Mutable document and undo history. Renderer and workers only see snapshots.
use super::{
    Edits, Manifest, PHASES,
    project::{self, Project},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub struct Document {
    project: Project,
    pub path: Option<PathBuf>,
    saved: Value,
    back: Vec<Value>,
    forward: Vec<Value>,
    watch: Option<(String, Option<Stamp>)>,
    pub selected: String,
}
type Stamp = (u64, i64, i64, u64);

fn stamp(path: &str) -> Option<Stamp> {
    fs::metadata(path)
        .ok()
        .map(|m| (m.ino(), m.mtime(), m.mtime_nsec(), m.len()))
}

pub fn field<'a>(cmd: &'a Value, key: &str) -> io::Result<&'a str> {
    cmd[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("expected {key}")))
}

pub fn active(draft: &Value, index: usize) -> &str {
    let p = (0..=index)
        .rev()
        .map(|i| &draft["phases"][i])
        .find(|p| p["type"] != "hold");
    let Some(p) = p else { return "" };
    match p["type"].as_str() {
        Some("solid") => "solid",
        Some("gradient") => "gradient",
        _ => p["source"].as_str().unwrap_or_default(),
    }
}

fn assign(draft: &mut Value, i: usize, cmd: &Value) -> io::Result<()> {
    let index = match cmd["phase"].as_str() {
        Some("all") | None => i,
        Some(name) => PHASES
            .iter()
            .position(|p| *p == name)
            .ok_or_else(|| io::Error::other("unknown phase"))?,
    };
    let mut value = draft["phases"][index].clone();
    for key in ["type", "source", "effect", "ms", "a", "b"] {
        if let Some(v) = cmd.get(key) {
            value[key] = v.clone();
        }
    }
    for j in 0..PHASES.len() {
        if j == index || cmd["phase"] == "all" {
            value["cue"] = draft["phases"][j]["cue"].clone();
            draft["phases"][j] = value.clone();
        }
    }
    Ok(())
}

fn video(draft: &mut Value, id: &str, cmd: &Value) -> io::Result<()> {
    if draft["assets"][id]["type"] != "video" {
        return Err(io::Error::other("select a video first"));
    }
    if let Some(flag) = cmd.get("loop") {
        draft["assets"][id]["loop"] = json!(serde_json::from_value::<bool>(flag.clone())?);
    }
    if let Some(key) = cmd.get("fallback") {
        if !key.is_null()
            && !key
                .as_str()
                .is_some_and(|k| draft["assets"][k]["type"] == "image")
        {
            return Err(io::Error::other("choose a fallback image asset"));
        }
        draft["assets"][id]["fallback"] = key.clone();
    }
    Ok(())
}

const PASSES: [&str; 5] = [
    "chrome_hexrain.frag",
    "chrome_hexrain_cells.frag",
    "chrome_hexrain_light.frag",
    "chrome_hexrain_scatter.frag",
    "chrome_hexrain_desktop.frag",
];

fn source_path(draft: &Value, id: &str, file: &str) -> Option<PathBuf> {
    let env = |key, default: Option<&str>| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .or_else(|| default.map(PathBuf::from))
    };
    match id {
        "hexrain" => Some(super::export::bundle(draft["nativeTurns"] != false).join(file)),
        "hanami" | "horizon" => Some(
            env(
                "HALMASUIT_STUDIO_BACKDROPS",
                option_env!("HALMASUIT_STUDIO_BACKDROPS"),
            )
            .unwrap_or_else(|| PathBuf::from("backdrops"))
            .join(id)
            .join("main.glsl"),
        ),
        _ => draft["assets"][id]["path"].as_str().map(PathBuf::from),
    }
}

fn source(draft: &Value, id: &str, file: &str) -> String {
    let asset = &draft["assets"][id];
    if !matches!(id, "hexrain" | "horizon" | "hanami") && asset["type"] != "shader" {
        return String::new();
    }
    asset["files"][file]
        .as_str()
        .or_else(|| asset["text"].as_str())
        .map(str::to_owned)
        .or_else(|| fs::read_to_string(source_path(draft, id, file)?).ok())
        .unwrap_or_default()
}

fn edit_source(draft: &mut Value, id: &str, file: &str, text: &str) -> io::Result<()> {
    let asset = &mut draft["assets"][id];
    if matches!(id, "hexrain" | "hanami" | "horizon") && asset.is_null() {
        *asset = json!({"name":id,"type":"shader"});
    }
    if asset["type"] != "shader" {
        return Err(io::Error::other("select a shader first"));
    }
    if id == "hexrain" {
        if !PASSES.contains(&file) {
            return Err(io::Error::other("unknown Hexrain pass"));
        }
        asset["files"][file] = json!(text);
    } else {
        asset["text"] = json!(text);
    }
    Ok(())
}

impl Document {
    pub fn open(path: Option<&Path>) -> io::Result<Self> {
        let project = Project::open(path)?;
        Ok(Self {
            saved: project.draft.clone(),
            project,
            path: path
                .filter(|p| {
                    !p.extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("glsl"))
                })
                .map(PathBuf::from),
            back: vec![],
            forward: vec![],
            selected: PASSES[0].into(),
            watch: None,
        })
    }
    pub const fn draft(&self) -> &Value {
        &self.project.draft
    }
    pub fn dirty(&self) -> bool {
        self.draft() != &self.saved
    }
    pub fn save(&mut self, path: Option<&str>) -> io::Result<()> {
        let dest = path
            .map(PathBuf::from)
            .or_else(|| self.path.clone())
            .ok_or_else(|| io::Error::other("choose a draft path"))?;
        self.project.save(&dest)?;
        self.path = Some(dest);
        self.saved = self.draft().clone();
        Ok(())
    }
    pub fn replace(&mut self, next: Value) -> io::Result<()> {
        project::validate(&next)?;
        if self.draft() != &next {
            self.back
                .push(std::mem::replace(&mut self.project.draft, next));
            self.forward.clear();
        }
        Ok(())
    }
    pub fn edit(&mut self, index: usize, cmd: &Value) -> io::Result<Value> {
        let op = field(cmd, "op")?;
        let id = active(self.draft(), index).to_owned();
        if matches!(op, "undo" | "redo") {
            let (from, to) = if op == "undo" {
                (&mut self.back, &mut self.forward)
            } else {
                (&mut self.forward, &mut self.back)
            };
            let next = from
                .pop()
                .ok_or_else(|| io::Error::other("no more history"))?;
            to.push(std::mem::replace(&mut self.project.draft, next));
            return Ok(Value::Null);
        }
        let mut next = self.draft().clone();
        let mut result = Value::Null;
        match op {
            "set" | "get" | "reset" => result = project::edit(&mut next, &id, cmd)?,
            "nativeTurns" => next["nativeTurns"] = cmd["value"].clone(),
            "video" => video(&mut next, &id, cmd)?,
            "assign" => assign(&mut next, index, cmd)?,
            "import" => {
                let kind = field(cmd, "type")?;
                let new = project::import(&mut next, Path::new(field(cmd, "path")?), kind)?;
                assign(
                    &mut next,
                    index,
                    &json!({"type":kind,"source":new,"phase":cmd["phase"]}),
                )?;
                result = json!(new);
            }
            "relink" => {
                let target = cmd["id"].as_str().unwrap_or(&id);
                if next["assets"][target].is_null() {
                    return Err(io::Error::other("missing asset"));
                }
                next["assets"][target]["path"] = json!(std::path::absolute(field(cmd, "path")?)?);
                project::reload(&mut next, target)?;
            }
            "source" => {
                let file = cmd["file"].as_str().unwrap_or(&self.selected);
                edit_source(&mut next, &id, file, field(cmd, "text")?)?;
                if id == "hexrain" {
                    self.selected = file.to_owned();
                }
            }
            "pass" => {
                let name = field(cmd, "file")?;
                if !PASSES.contains(&name) {
                    return Err(io::Error::other("unknown pass"));
                }
                name.clone_into(&mut self.selected);
            }
            "reload" if matches!(id.as_str(), "hexrain" | "hanami" | "horizon") => {
                let path = source_path(&next, &id, &self.selected)
                    .ok_or_else(|| io::Error::other("missing shader bundle"))?;
                let text = fs::read_to_string(path)?;
                edit_source(&mut next, &id, &self.selected, &text)?;
            }
            "reload" => project::reload(&mut next, &id)?,
            _ => return Err(io::Error::other("unknown Studio operation")),
        }
        self.replace(next)?;
        Ok(result)
    }
    // Establish the baseline before returning an import or cue reply.
    pub fn watch_active(&mut self, i: usize) {
        let asset = &self.draft()["assets"][active(self.draft(), i)];
        let Some(path) = asset["path"].as_str().filter(|_| asset["type"] == "shader") else {
            self.watch = None;
            return;
        };
        if self.watch.as_ref().is_none_or(|(key, _)| key != path) {
            self.watch = stamp(path).map(|s| (path.to_owned(), Some(s)));
        }
    }
    pub fn changed_on_disk(&mut self, i: usize) -> io::Result<bool> {
        let id = active(self.draft(), i);
        let asset = &self.draft()["assets"][id];
        let Some(path) = asset["path"].as_str().filter(|_| asset["type"] == "shader") else {
            self.watch = None;
            return Ok(false);
        };
        let stamp = stamp(path);
        let key = path.to_owned();
        let changed = self
            .watch
            .as_ref()
            .is_some_and(|(p, s)| p == &key && *s != stamp);
        let missing = stamp.is_none()
            && self
                .watch
                .as_ref()
                .is_none_or(|(p, s)| p != &key || s.is_some());
        self.watch = Some((key, stamp));
        if changed || missing {
            self.edit(i, &json!({"op":"reload"}))?;
        }
        Ok(changed)
    }
    pub fn inspect(&self, i: usize) -> Value {
        let draft = self.draft();
        let id = active(draft, i);
        let manifest = project::describe(draft, id).unwrap_or_default();
        let values = serde_json::from_value::<Manifest>(manifest.clone())
            .ok()
            .map(|m| {
                let edits: Edits =
                    serde_json::from_value(draft["controls"][id].clone()).unwrap_or_default();
                m.resolve(&edits, Some(PHASES[i]))
            });
        let files = if id == "hexrain" {
            PASSES.as_slice()
        } else {
            &[]
        };
        json!({"draft":draft,"active":id,"path":self.path,"dirty":self.dirty(),"manifest":manifest,"values":values,
            "source_text":source(draft,id,&self.selected),"files":files,"file":self.selected,
            "export_errors":super::export::diagnostics(draft)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_tracks_save_point_and_retains_builtin_pass_edits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("project.json");
        let mut doc = Document::open(None)?;
        doc.edit(
            3,
            &json!({"op":"source","file":PASSES[1],"text":"// edited pass"}),
        )?;
        doc.edit(3, &json!({"op":"set","key":"frontSunCount","value":5}))?;
        doc.save(path.to_str())?;
        let restored = Document::open(Some(&path))?;
        assert_eq!(restored.draft(), doc.draft());
        assert_eq!(
            source(restored.draft(), "hexrain", PASSES[1]),
            "// edited pass"
        );
        doc.edit(3, &json!({"op":"undo"}))?;
        assert!(doc.dirty());
        assert_eq!(doc.inspect(3)["values"]["frontSunCount"], 3);
        doc.edit(3, &json!({"op":"redo"}))?;
        assert!(!doc.dirty());
        Ok(())
    }

    #[test]
    fn failed_reloads_keep_live_source_and_atomic_replacements_recover() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        assert!(!doc.changed_on_disk(1)?);
        fs::remove_file(&path)?;
        assert!(doc.changed_on_disk(1).is_err());
        assert_eq!(doc.inspect(1)["source_text"], "first");
        let replacement = dir.path().join("swap");
        fs::write(&replacement, "second")?;
        fs::rename(replacement, path)?;
        assert!(doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "second");
        Ok(())
    }

    #[test]
    fn apply_all_preserves_cue_names_and_invalid_assignments_are_atomic() -> io::Result<()> {
        let mut doc = Document::open(None)?;
        doc.edit(1, &json!({"op":"assign","source":"hanami","phase":"all"}))?;
        let original = doc.draft().clone();
        assert!(doc.edit(0, &json!({"op":"assign","type":"hold"})).is_err());
        assert_eq!(&original, doc.draft());
        for (i, name) in PHASES.iter().enumerate() {
            assert_eq!(active(&original, i), "hanami");
            assert!(
                original["phases"][i]["cue"]
                    .as_str()
                    .unwrap()
                    .eq_ignore_ascii_case(name)
            );
        }
        Ok(())
    }
}
