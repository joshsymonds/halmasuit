//! Mutable document and undo history. Renderer and workers only see snapshots.
use super::{
    Edits, Manifest, PHASES, journey,
    project::{self, Project},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub struct Document {
    project: Project,
    pub path: Option<PathBuf>,
    saved: Value,
    reserved_imports: HashSet<u64>,
    held_row: Option<usize>,
    current_resume: Option<bool>,
    back: Vec<Vec<Change>>,
    forward: Vec<Vec<Change>>,
    watch: Option<ShaderWatch>,
    pub selected: String,
}

// Each change exchanges its payload with the live draft. Undo and redo thus
// share one representation and never retain unchanged assets or controls.
enum Change {
    Field(String, Vec<Self>),
    Member(String, Option<Value>),
    Item(usize, Vec<Self>),
    Text {
        start: usize,
        len: usize,
        previous: String,
    },
    Tail(usize, Vec<Value>),
    Replace(Value),
}

impl Change {
    fn between(old: &Value, new: &Value) -> Vec<Self> {
        let mut changes = Vec::new();
        match (old, new) {
            (Value::Object(a), Value::Object(b)) => {
                for (key, value) in a {
                    if let Some(next) = b.get(key) {
                        let nested = Self::between(value, next);
                        if !nested.is_empty() {
                            changes.push(Self::Field(key.clone(), nested));
                        }
                    } else {
                        changes.push(Self::Member(key.clone(), Some(value.clone())));
                    }
                }
                for key in b.keys().filter(|key| !a.contains_key(*key)) {
                    changes.push(Self::Member(key.clone(), None));
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                if a.len() != b.len() {
                    let shared = a.len().min(b.len());
                    changes.push(Self::Tail(shared, a[shared..].to_vec()));
                }
                for (i, (value, next)) in a.iter().zip(b).enumerate() {
                    let nested = Self::between(value, next);
                    if !nested.is_empty() {
                        changes.push(Self::Item(i, nested));
                    }
                }
            }
            _ if old == new => {}
            (Value::String(a), Value::String(b)) => Self::text(a, b, 0, &mut changes),
            _ => changes.push(Self::Replace(old.clone())),
        }
        changes
    }

    fn text(old: &str, new: &str, offset: usize, changes: &mut Vec<Self>) {
        let head = common_bytes(old.chars(), new.chars());
        let tail = common_bytes(old[head..].chars().rev(), new[head..].chars().rev());
        let a = &old[head..old.len() - tail];
        let b = &new[head..new.len() - tail];
        let start = offset + head;
        // Split around a shared interior block. Each split shrinks the old
        // side geometrically, even when the shader repeats the same line.
        if let Some((left, right, size)) = shared_block(a, b) {
            // Offsets refer to the new text. Undo from right to left so
            // earlier offsets survive insertions and deletions.
            Self::text(
                &a[left + size..],
                &b[right + size..],
                start + right + size,
                changes,
            );
            Self::text(&a[..left], &b[..right], start, changes);
        } else if !a.is_empty() || !b.is_empty() {
            changes.push(Self::Text {
                start,
                len: b.len(),
                previous: a.to_owned(),
            });
        }
    }

    fn exchange(changes: &mut [Self], current: &mut Value) {
        for change in changes.iter_mut() {
            match change {
                Self::Field(key, nested) => Self::exchange(nested, &mut current[key.as_str()]),
                Self::Item(i, nested) => Self::exchange(nested, &mut current[*i]),
                Self::Member(key, value) => {
                    let map = current
                        .as_object_mut()
                        .expect("history member belongs to object");
                    *value = match value.take() {
                        Some(v) => map.insert(key.clone(), v),
                        None => map.remove(key),
                    };
                }
                Self::Text {
                    start,
                    len,
                    previous,
                } => {
                    let Value::String(text) = current else {
                        unreachable!("history text belongs to string")
                    };
                    let range = *start..*start + *len;
                    let removed = text[range.clone()].to_owned();
                    text.replace_range(range, previous);
                    *len = previous.len();
                    *previous = removed;
                }
                Self::Tail(shared, previous) => {
                    let items = current
                        .as_array_mut()
                        .expect("history tail belongs to array");
                    let removed = items.split_off(*shared);
                    items.append(previous);
                    *previous = removed;
                }
                Self::Replace(value) => std::mem::swap(value, current),
            }
        }
        // Redo must restore each offset in the inverse order of undo.
        changes.reverse();
    }
}

fn shared_block(a: &str, b: &str) -> Option<(usize, usize, usize)> {
    const BLOCK: usize = 128;
    if a.len().min(b.len()) < BLOCK * 4 {
        return None;
    }
    for center in [a.len() / 2, a.len() / 4, a.len() - a.len() / 4] {
        let left = a.floor_char_boundary(center - BLOCK / 2);
        let block = &a[left..a.ceil_char_boundary(left + BLOCK)];
        // Prefer aligned matches in repeated whitespace. Search for the
        // block as well when a preceding edit shifted the remaining text.
        let right = [Some(left), b.len().checked_sub(a.len() - left)]
            .into_iter()
            .flatten()
            .find(|&i| b.get(i..).is_some_and(|s| s.starts_with(block)))
            .or_else(|| {
                let at = b.floor_char_boundary(left.min(b.len()));
                let end = b.floor_char_boundary((at + block.len()).min(b.len()));
                [b[..end].rfind(block), b[at..].find(block).map(|i| at + i)]
                    .into_iter()
                    .flatten()
                    .min_by_key(|i| i.abs_diff(left))
            });
        if let Some(right) = right {
            return Some((left, right, block.len()));
        }
    }
    None
}

fn common_bytes(a: impl Iterator<Item = char>, b: impl Iterator<Item = char>) -> usize {
    a.zip(b)
        .take_while(|(x, y)| x == y)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

fn import_numbers(draft: &Value) -> impl Iterator<Item = u64> {
    draft["assets"]
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::keys)
        .filter_map(|id| id.strip_prefix("file-")?.parse().ok())
}

struct ShaderWatch {
    id: String,
    path: String,
    baseline: Option<Stamp>,
    failed: bool,
    // The top undo entry spans the current run of automatic reloads.
    grouped: bool,
}

type Stamp = (u64, i64, i64, u64);

fn stamp(path: &str) -> io::Result<Stamp> {
    let m = fs::metadata(path)?;
    // A metadata lookup can succeed even when the shader cannot be read.
    nix::unistd::access(path, nix::unistd::AccessFlags::R_OK)?;
    Ok((m.ino(), m.mtime(), m.mtime_nsec(), m.len()))
}

pub fn field<'a>(cmd: &'a Value, key: &str) -> io::Result<&'a str> {
    cmd[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("expected {key}")))
}

fn effective_phase(draft: &Value, index: usize) -> &Value {
    (0..=index)
        .rev()
        .map(|i| &draft["phases"][i])
        .find(|p| p["type"] != "hold")
        .unwrap_or(&Value::Null)
}

fn asset_id(phase: &Value) -> Option<&str> {
    match phase["type"].as_str()? {
        "shader" | "video" | "image" => phase["source"].as_str(),
        _ => None,
    }
}

pub fn active(draft: &Value, index: usize) -> &str {
    let phase = effective_phase(draft, index);
    asset_id(phase)
        .or_else(|| phase["type"].as_str())
        .unwrap_or_default()
}

fn preview(draft: &mut Value, cmd: &Value) -> io::Result<()> {
    let name = field(cmd, "phase")?;
    let i = PHASES
        .iter()
        .position(|p| *p == name)
        .ok_or_else(|| io::Error::other("unknown phase"))?;
    let phase = &mut draft["phases"][i];
    let (key, value, reset) = if cmd["op"] == "chrome" {
        ("chrome", &cmd["mode"], json!("off"))
    } else {
        if i == 0 {
            return Err(io::Error::other("Boot starts at zero"));
        }
        ("start_ms", &cmd["ms"], json!(super::story::DEFAULT.0[i]))
    };
    if *value == reset {
        phase.as_object_mut().expect("validated phase").remove(key);
    } else {
        phase[key] = value.clone();
    }
    Ok(())
}

fn turn(draft: &mut Value, cmd: &Value, imported_resume: bool) -> io::Result<Value> {
    let phase = field(cmd, "phase")?;
    if phase == "boot" || cmd.get("ms").is_none() {
        return Err(io::Error::other("select an incoming turn and duration"));
    }
    let edit = if cmd["ms"].is_null() || cmd["ms"] == "native" {
        json!({"op":"reset","phase":phase,"key":"stage"})
    } else {
        let phases = &draft["controls"]["hexrain"]["phases"];
        let target = if phase == "unlock" && phases[phase]["stage"].is_null() && !imported_resume {
            "desktop"
        } else {
            phase
        };
        let value = project::edit(
            draft,
            "hexrain",
            &json!({"op":"get","phase":target,"key":"stage"}),
        )?;
        let timing = |key: &str, default| {
            cmd.get(key)
                .or_else(|| value["target"].get(key))
                .cloned()
                .unwrap_or(default)
        };
        json!({"op":"set","key":"stage","phase":phase,"value":value["value"],
            "duration_ms":cmd["ms"],"easing":timing("easing",json!("linear")),"delay_ms":timing("delay_ms",json!(0))})
    };
    project::edit(draft, "hexrain", &edit)
}

fn assign(draft: &mut Value, i: usize, cmd: &Value) -> io::Result<()> {
    let index = match cmd["phase"].as_str() {
        Some("all") | None => i,
        Some(name) => PHASES
            .iter()
            .position(|p| *p == name)
            .ok_or_else(|| io::Error::other("unknown phase"))?,
    };
    // Native Desktop and Resume share a source, but have distinct incoming
    // effects. Never overwrite a separately authored or imported Unlock.
    let mirror = index == 3
        && journey::inherits(draft)
        && ["type", "source", "a", "b"]
            .iter()
            .all(|k| draft["phases"][3][*k] == draft["phases"][5][*k]);
    for j in 0..PHASES.len() {
        if j == index || cmd["phase"] == "all" {
            for key in ["type", "source", "effect", "ms", "a", "b"] {
                if let Some(v) = cmd.get(key) {
                    draft["phases"][j][key] = v.clone();
                    if mirror && !matches!(key, "effect" | "ms") {
                        draft["phases"][5][key] = v.clone();
                    }
                }
            }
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

use super::project::PASSES;

fn source_path(draft: &Value, id: &str, file: &str) -> Option<PathBuf> {
    match id {
        "hexrain" => Some(super::export::bundle(draft["nativeTurns"] != false).join(file)),
        "hanami" | "horizon" => Some(project::preset_dir(id).join("main.glsl")),
        _ => draft["assets"][id]["path"].as_str().map(PathBuf::from),
    }
}

fn source(draft: &Value, id: &str, file: &str) -> String {
    let asset = &draft["assets"][id];
    if !matches!(id, "hexrain" | "horizon" | "hanami") && asset["type"] != "shader" {
        return String::new();
    }
    let embedded = if id == "hexrain" {
        asset["files"][file].as_str()
    } else {
        asset["text"].as_str()
    };
    embedded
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
            held_row: None,
            current_resume: None,
            reserved_imports: import_numbers(&project.draft).collect(),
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
    pub fn simulator(path: Option<&Path>) -> io::Result<Self> {
        let mut doc = Self::open(path)?;
        if path.is_none() {
            journey::start(&mut doc.project.draft);
            doc.saved = doc.project.draft.clone();
        }
        Ok(doc)
    }
    // A hold after Logout can inherit a different source than the same
    // row after Boot. The inspector and file watcher follow the visit.
    pub fn follow(&mut self, clock: &super::transport::Clock) {
        self.current_resume = clock
            .prefix()
            .last()
            .filter(|e| e.row() == 5)
            .map(super::story::history::Event::legacy);
        self.held_row = clock
            .prefix()
            .iter()
            .rev()
            .map(super::story::history::Event::row)
            .find(|&i| self.draft()["phases"][i]["type"] != "hold");
    }

    fn imported_resume(&self) -> bool {
        self.current_resume
            .unwrap_or_else(|| journey::imported(self.draft(), 5))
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
        self.end_reload_run();
        Ok(())
    }
    const fn end_reload_run(&mut self) {
        if let Some(watch) = &mut self.watch {
            watch.grouped = false;
        }
    }
    pub fn replace(&mut self, next: Value) -> io::Result<()> {
        project::validate(&next)?;
        self.end_reload_run();
        self.record(next);
        Ok(())
    }
    fn record(&mut self, next: Value) -> bool {
        let changes = Change::between(self.draft(), &next);
        if changes.is_empty() {
            return false;
        }
        self.reserved_imports.extend(import_numbers(&next));
        self.project.draft = next;
        self.back.push(changes);
        self.forward.clear();
        true
    }
    fn import(&self, next: &mut Value, index: usize, cmd: &Value) -> io::Result<Value> {
        let kind = field(cmd, "type")?;
        // Buffers outlive undo. Reserve IDs across branches, but leave
        // gaps below sparse IDs from the draft available for imports.
        let serial = (1..=u64::MAX)
            .find(|n| !self.reserved_imports.contains(n))
            .ok_or_else(|| io::Error::other("asset IDs exhausted"))?;
        let new = format!("file-{serial}");
        let temporary = project::import(next, Path::new(field(cmd, "path")?), kind)?;
        if temporary != new {
            let assets = next["assets"].as_object_mut().expect("validated assets");
            let asset = assets.remove(&temporary).expect("imported asset");
            assets.insert(new.clone(), asset);
        }
        assign(
            next,
            index,
            &json!({"type":kind,"source":new,"phase":cmd["phase"]}),
        )?;
        Ok(json!(new))
    }

    pub fn edit(&mut self, index: usize, cmd: &Value) -> io::Result<Value> {
        let op = field(cmd, "op")?;
        // Empty IDs are forbidden by project validation. A color label
        // can be a valid asset ID, so never use it as a lookup key.
        let id = asset_id(effective_phase(
            self.draft(),
            self.held_row.unwrap_or(index),
        ))
        .unwrap_or_default()
        .to_owned();
        if matches!(op, "undo" | "redo") {
            let (from, to) = if op == "undo" {
                (&mut self.back, &mut self.forward)
            } else {
                (&mut self.forward, &mut self.back)
            };
            let mut changes = from
                .pop()
                .ok_or_else(|| io::Error::other("no more history"))?;
            Change::exchange(&mut changes, &mut self.project.draft);
            to.push(changes);
            self.end_reload_run();
            return Ok(Value::Null);
        }
        if op == "pass" {
            let name = field(cmd, "file")?;
            if id != "hexrain" || !PASSES.contains(&name) {
                return Err(io::Error::other("unknown pass"));
            }
            name.clone_into(&mut self.selected);
            self.end_reload_run();
            return Ok(Value::Null);
        }
        let mut next = self.draft().clone();
        let mut result = Value::Null;
        match op {
            "set" | "get" | "reset" => result = project::edit(&mut next, &id, cmd)?,
            "nativeTurns" => next["nativeTurns"] = cmd["value"].clone(),
            "video" => video(&mut next, &id, cmd)?,
            "record" | "scenario" | "new_scenario" | "retime_event" => {
                journey::edit(&mut next, cmd)?;
            }
            "turn" => result = turn(&mut next, cmd, self.imported_resume())?,
            "retime" if next.get("journeys").is_some() => {
                let phase = field(cmd, "phase")?;
                let h = journey::history(&next)?;
                let i = h
                    .events()
                    .iter()
                    .position(|e| PHASES[e.row()] == phase)
                    .ok_or_else(|| io::Error::other("cue not on this journey"))?;
                journey::edit(
                    &mut next,
                    &json!({"op":"retime_event","index":i,"ms":cmd["ms"]}),
                )?;
            }
            "retime" | "chrome" => preview(&mut next, cmd)?,
            "assign" => assign(&mut next, index, cmd)?,
            "import" => result = self.import(&mut next, index, cmd)?,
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
            "reload" if matches!(id.as_str(), "hexrain" | "hanami" | "horizon") => {
                let path = source_path(&next, &id, &self.selected)
                    .ok_or_else(|| io::Error::other("missing shader bundle"))?;
                let text = fs::read_to_string(path)?;
                edit_source(&mut next, &id, &self.selected, &text)?;
            }
            "reload" => project::reload(&mut next, &id)?,
            _ => return Err(io::Error::other("unknown Studio operation")),
        }
        if op != "get" {
            self.replace(next)?;
        }
        Ok(result)
    }
    // Establish the baseline before returning an import or cue reply.
    pub fn watch_active(&mut self, i: usize) {
        let Some(id) = asset_id(effective_phase(self.draft(), self.held_row.unwrap_or(i))) else {
            self.watch = None;
            return;
        };
        let asset = &self.draft()["assets"][id];
        let Some(path) = asset["path"].as_str().filter(|_| asset["type"] == "shader") else {
            self.watch = None;
            return;
        };
        if self
            .watch
            .as_ref()
            .is_none_or(|w| w.id != id || w.path != path)
        {
            self.watch = Some(ShaderWatch {
                id: id.to_owned(),
                path: path.to_owned(),
                baseline: stamp(path).ok(),
                failed: false,
                grouped: false,
            });
        }
    }
    pub fn changed_on_disk(&mut self, i: usize) -> io::Result<bool> {
        self.watch_active(i);
        let Some(watch) = &mut self.watch else {
            return Ok(false);
        };
        // Keep the last successful stamp across both stat and reload
        // errors. Signal recovery once so the app clears its diagnostic,
        // even when the same file returned and the draft must stay intact.
        let recovering = std::mem::replace(&mut watch.failed, true);
        let current = stamp(&watch.path)?;
        if Some(current) == watch.baseline {
            watch.failed = false;
            return Ok(recovering);
        }
        let mut next = self.project.draft.clone();
        project::reload(&mut next, &watch.id)?;
        watch.baseline = Some(current);
        watch.failed = false;
        if next == self.project.draft {
            return Ok(true);
        }
        // Once the replacement is validated, recover the pre-run draft
        // and compute one reversible delta to the latest source and manifest.
        if watch.grouped {
            let mut previous = self.back.pop().expect("automatic reload entry");
            Change::exchange(&mut previous, &mut self.project.draft);
        }
        let grouped = self.record(next);
        self.watch.as_mut().expect("active watch").grouped = grouped;
        Ok(true)
    }
    pub fn inspect(&self, i: usize) -> Value {
        let draft = self.draft();
        let source_row = self.held_row.unwrap_or(i);
        let asset = asset_id(effective_phase(draft, source_row));
        let id = asset.unwrap_or_default();
        let manifest = project::describe(draft, id).unwrap_or_default();
        let values = serde_json::from_value::<Manifest>(manifest.clone())
            .ok()
            .map(|m| {
                let edits: Edits =
                    serde_json::from_value(draft["controls"][id].clone()).unwrap_or_default();
                let parent = match i {
                    5 if !self.imported_resume() => "desktop",
                    1 if !journey::imported(draft, 1) => "boot",
                    _ => return m.resolve(&edits, Some(PHASES[i])),
                };
                let mut values = m.resolve(&edits, Some(parent));
                if let Some(targets) = edits.phases.get(PHASES[i]) {
                    for (key, target) in targets {
                        values[key] = target.value.clone();
                    }
                }
                values
            });
        let (files, file) = if id == "hexrain" {
            (PASSES.as_slice(), self.selected.as_str())
        } else if matches!(id, "hanami" | "horizon") || draft["assets"][id]["type"] == "shader" {
            (["main"].as_slice(), "main")
        } else {
            ([].as_slice(), "")
        };
        let mut details = json!({"draft":draft,"active":active(draft, source_row),"asset_id":asset,"path":self.path,"dirty":self.dirty(),"manifest":manifest,"values":values,
            "files":files,"file":file,
            "transitions":super::story::transitions(draft),
            "export_errors":super::export::diagnostics(draft)});
        details["imported_resume"] = json!(self.imported_resume());
        journey::describe(draft, &mut details);
        details["source_text"] = Value::String(source(draft, id, file));
        details
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_file_recovery_preserves_applied_edit() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        let away = dir.path().join("away");
        fs::write(&path, "void main() {}")?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(0);
        let edit = "void main() { /* edited */ }";
        doc.edit(0, &json!({"op":"source","text":edit}))?;
        fs::rename(&path, &away)?;
        assert!(doc.changed_on_disk(0).is_err());
        fs::rename(away, path)?;
        assert!(doc.changed_on_disk(0)?);
        assert_eq!(doc.inspect(0)["source_text"], edit);
        assert!(doc.dirty());
        assert!(!doc.changed_on_disk(0)?);
        doc.edit(0, &json!({"op":"undo"}))?;
        assert!(!doc.dirty());
        Ok(())
    }

    #[test]
    fn colors_never_target_like_named_assets() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "void main() {}")?;
        for id in ["solid", "gradient"] {
            let mut doc = Document::open(None)?;
            let mut draft = doc.draft().clone();
            draft["assets"][id] =
                json!({"type":"shader","name":"Sky","path":path,"text":"void main() {}"});
            draft["phases"][0]["type"] = json!(id);
            draft["phases"][1]["type"] = json!("hold");
            draft["phases"][3]["source"] = json!(id);
            doc.replace(draft.clone())?;
            let edit = json!({"op":"source","text":"void main() { /* edited */ }"});
            for i in [0, 1] {
                let view = doc.inspect(i);
                assert_eq!(view["active"], id);
                assert_eq!(view["source_text"], "");
                assert_eq!(view["files"], json!([]));
                assert!(view["asset_id"].is_null());
                doc.watch_active(i);
                assert!(doc.watch.is_none());
                assert!(doc.edit(i, &edit).is_err());
                assert!(doc.edit(i, &json!({"op":"reload"})).is_err());
                assert_eq!(doc.draft(), &draft);
            }
            doc.edit(3, &edit)?;
            assert_eq!(doc.inspect(3)["asset_id"], id);
            assert_eq!(doc.inspect(3)["source_text"], edit["text"]);
        }
        Ok(())
    }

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

    fn bytes(delta: &[Change]) -> usize {
        delta
            .iter()
            .map(|change| match change {
                Change::Field(_, nested) => bytes(nested),
                Change::Text { previous, .. } => previous.len(),
                _ => panic!("expected a text edit"),
            })
            .sum()
    }

    #[test]
    fn shifted_unicode_spans_exchange_in_reverse_order() {
        let middle = "λ🌕".repeat(500);
        let old = json!(format!("before{middle}abc{middle}end"));
        let new = json!(format!("🚀{middle}longer{middle}"));
        let mut changes = Change::between(&old, &new);
        let mut current = new.clone();
        for _ in 0..3 {
            assert!(bytes(&changes) < 128);
            Change::exchange(&mut changes, &mut current);
            assert_eq!(current, old);
            assert!(bytes(&changes) < 128);
            Change::exchange(&mut changes, &mut current);
            assert_eq!(current, new);
        }
    }

    #[test]
    fn distant_reloads_retain_one_span_across_undo_and_redo() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        let swap = dir.path().join("swap");
        let padding = " ".repeat(2 * 1024 * 1024);
        let shader = |n: usize| format!("//{n}{padding}\nvoid main() {{}}\n//{n}");
        fs::write(&path, shader(0))?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        for n in 1..=6 {
            fs::write(&swap, shader(n))?;
            fs::rename(&swap, &path)?;
            assert!(doc.changed_on_disk(1)?);
            assert_eq!(doc.back.len(), 1);
            assert!(bytes(&doc.back[0]) <= shader(n).len());
        }
        doc.save(dir.path().join("draft.json").to_str())?;
        doc.edit(1, &json!({"op":"undo"}))?;
        assert_eq!(doc.draft()["assets"]["file-1"]["text"], shader(0));
        assert!(doc.dirty());
        assert!(bytes(&doc.forward[0]) <= shader(6).len());
        doc.edit(1, &json!({"op":"redo"}))?;
        assert!(!doc.dirty());
        assert!(bytes(&doc.back[0]) <= shader(0).len());
        Ok(())
    }

    #[test]
    fn saved_reloads_skip_unchanged_middle_in_both_directions() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        let swap = dir.path().join("swap");
        let padding = " ".repeat(2 * 1024 * 1024);
        let shader = |n: usize| format!("//{n}{padding}\nvoid main() {{}}\n//{n}");
        fs::write(&path, shader(0))?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        for n in 1..=10 {
            fs::write(&swap, shader(n))?;
            fs::rename(&swap, &path)?;
            assert!(doc.changed_on_disk(1)?);
            doc.save(dir.path().join("draft.json").to_str())?;
            assert_eq!(doc.back.len(), n);
            assert!(bytes(doc.back.last().unwrap()) < 128);
        }
        for n in (0..10).rev() {
            doc.edit(1, &json!({"op":"undo"}))?;
            assert_eq!(doc.draft()["assets"]["file-1"]["text"], shader(n));
            assert!(bytes(doc.forward.last().unwrap()) < 128);
        }
        for n in 1..=10 {
            doc.edit(1, &json!({"op":"redo"}))?;
            assert_eq!(doc.draft()["assets"]["file-1"]["text"], shader(n));
        }
        assert!(!doc.dirty());
        Ok(())
    }

    #[test]
    fn reload_runs_stop_at_save_and_manual_edits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        let swap = dir.path().join("swap");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        let update = |doc: &mut Document, text: &str| -> io::Result<bool> {
            fs::write(&swap, text)?;
            fs::rename(&swap, &path)?;
            doc.changed_on_disk(1)
        };
        update(&mut doc, "second")?;
        update(&mut doc, "first")?;
        assert_eq!(doc.back.len(), 0);
        update(&mut doc, "saved")?;
        doc.save(dir.path().join("draft.json").to_str())?;
        update(&mut doc, "third")?;
        doc.edit(1, &json!({"op":"source","text":"manual"}))?;
        update(&mut doc, "fourth")?;
        let controls = dir.path().join("controls.json");
        fs::write(&controls, "broken")?;
        let shader = project::custom_example("glsl");
        assert!(update(&mut doc, shader).is_err());
        assert_eq!(doc.back.len(), 4);
        fs::write(&controls, project::custom_example("json"))?;
        assert!(doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], shader);
        let final_draft = doc.draft().clone();
        assert_eq!(final_draft["assets"]["file-1"]["manifest"]["id"], "stripes");
        for text in ["manual", "third", "saved"] {
            doc.edit(1, &json!({"op":"undo"}))?;
            assert_eq!(doc.inspect(1)["source_text"], text);
        }
        assert!(!doc.dirty());
        for _ in 0..3 {
            doc.edit(1, &json!({"op":"redo"}))?;
        }
        assert_eq!(doc.draft(), &final_draft);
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

    #[test]
    fn history_retains_only_changed_spans_and_round_trips_extensions() -> io::Result<()> {
        let mut doc = Document::open(None)?;
        let large = "λ".repeat(100_000);
        let mut before = doc.draft().clone();
        before["extension"] = json!({"source":format!("{large}🌕tail"),"other":large,"old":null});
        doc.replace(before.clone())?;
        let mut after = before.clone();
        after["extension"] = json!({"source":format!("{large}🌖!tail"),"other":large,"new":[1]});
        doc.replace(after.clone())?;
        let [Change::Field(key, nested)] = doc.back.last().unwrap().as_slice() else {
            panic!("only the extension should be retained");
        };
        assert_eq!(key, "extension");
        assert_eq!(nested.len(), 3);
        assert!(nested.iter().any(|change| matches!(change,
            Change::Field(k, span) if k == "source" && matches!(span.as_slice(),
                [Change::Text {previous, ..}] if previous == "🌕"))));
        for _ in 0..2 {
            doc.edit(0, &json!({"op":"undo"}))?;
            assert_eq!(doc.draft(), &before);
            doc.edit(0, &json!({"op":"redo"}))?;
            assert_eq!(doc.draft(), &after);
        }
        Ok(())
    }

    #[test]
    fn apply_all_patches_only_requested_fields() -> io::Result<()> {
        let mut doc = Document::open(None)?;
        let mut draft = doc.draft().clone();
        draft["phases"][0]["extension"] = json!({"custom":true});
        draft["phases"][0]["ms"] = json!(42);
        doc.replace(draft.clone())?;
        doc.edit(3, &json!({"op":"assign","phase":"all","effect":"cut"}))?;
        for phase in draft["phases"].as_array_mut().unwrap() {
            phase["effect"] = json!("cut");
        }
        assert_eq!(doc.draft(), &draft);
        Ok(())
    }

    #[test]
    fn single_file_shaders_are_independent_of_hexrain_pass() -> io::Result<()> {
        let mut doc = Document::open(None)?;
        let pass = json!({"op":"pass","file":PASSES[2]});
        doc.edit(0, &pass)?;
        for id in ["hanami", "horizon"] {
            doc.edit(1, &json!({"op":"assign","source":id}))?;
            assert!(doc.edit(1, &pass).is_err());
            doc.edit(1, &json!({"op":"source","file":"main","text":id}))?;
            let view = doc.inspect(1);
            assert_eq!(view["file"], "main");
            assert_eq!(view["source_text"], id);
        }
        assert_eq!(doc.inspect(0)["file"], PASSES[2]);
        Ok(())
    }

    #[test]
    fn reimport_same_path_starts_a_fresh_watch() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        fs::write(&path, "second")?;
        doc.edit(1, &json!({"op":"import","type":"shader","path":path}))?;
        doc.watch_active(1);
        doc.edit(1, &json!({"op":"source","text":"unsaved"}))?;
        doc.watch_active(1);
        assert!(!doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "unsaved");
        fs::write(path, "third")?;
        assert!(doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "third");
        Ok(())
    }

    #[test]
    fn unreadable_shader_recovers_after_same_stamp_repair() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        fs::write(&path, [0xff; 6])?;
        let modified = fs::metadata(&path)?.modified()?;
        assert!(doc.changed_on_disk(1).is_err());
        assert_eq!(doc.inspect(1)["source_text"], "first");
        fs::write(&path, "second")?;
        fs::File::open(&path)?.set_modified(modified)?;
        assert!(doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "second");
        doc.edit(1, &json!({"op":"undo"}))?;
        assert!(!doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "first");
        Ok(())
    }

    #[test]
    fn failed_read_recovers_even_when_shader_stamp_is_unchanged() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        let controls = dir.path().join("controls.json");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        doc.watch_active(1);
        fs::create_dir(&controls)?;
        fs::write(path, "second")?;
        assert!(doc.changed_on_disk(1).is_err());
        assert_eq!(doc.inspect(1)["source_text"], "first");
        doc.watch_active(1);
        fs::remove_dir(controls)?;
        assert!(doc.changed_on_disk(1)?);
        assert_eq!(doc.inspect(1)["source_text"], "second");
        assert!(!doc.changed_on_disk(1)?);
        Ok(())
    }

    #[test]
    fn maximum_asset_id_leaves_lower_ids_available_across_undo() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        let mut draft = doc.draft().clone();
        let max = format!("file-{}", u64::MAX);
        let asset = json!({"name":"existing","type":"shader","text":"keep"});
        draft["assets"][&max] = asset.clone();
        doc.replace(draft)?;
        let import = json!({"op":"import","type":"shader","path":path});
        assert_eq!(doc.edit(1, &import)?, "file-2");
        doc.edit(1, &json!({"op":"undo"}))?;
        assert_eq!(doc.edit(1, &import)?, "file-3");
        assert_eq!(doc.draft()["assets"][&max], asset);
        Ok(())
    }

    #[test]
    fn branching_after_undo_never_reuses_import_identity() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.glsl");
        fs::write(&path, "first")?;
        let mut doc = Document::open(Some(&path))?;
        let import = json!({"op":"import","type":"shader","path":path});
        assert_eq!(doc.edit(1, &import)?, "file-2");
        doc.edit(1, &json!({"op":"undo"}))?;
        fs::write(&path, "second")?;
        assert_eq!(doc.edit(1, &import)?, "file-3");
        assert!(doc.edit(1, &json!({"op":"redo"})).is_err());
        assert_eq!(doc.inspect(1)["file"], "main");
        assert_eq!(doc.inspect(1)["source_text"], "second");
        assert!(doc.draft()["assets"].get("file-2").is_none());
        Ok(())
    }

    #[test]
    fn shader_asset_inspection_and_reload_use_preset_bundle() -> io::Result<()> {
        let mut doc = Document::open(None)?;
        for id in ["hanami", "horizon"] {
            let root = std::env::var_os("HALMASUIT_STUDIO_BACKDROPS")
                .map(PathBuf::from)
                .or_else(|| option_env!("HALMASUIT_STUDIO_BACKDROPS").map(PathBuf::from))
                .unwrap_or_else(|| {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../backdrops")
                });
            let expected = fs::read_to_string(root.join(id).join("main.glsl"))?;
            doc.edit(0, &json!({"op":"assign","source":id}))?;
            assert_eq!(doc.inspect(0)["source_text"], expected);
            doc.edit(0, &json!({"op":"source","text":"edited"}))?;
            doc.edit(0, &json!({"op":"reload"}))?;
            assert_eq!(doc.inspect(0)["source_text"], expected);
        }
        Ok(())
    }
}

#[test]
fn retimed_cues_validate_round_trip_and_undo() -> io::Result<()> {
    let mut doc = Document::open(None)?;
    let original = doc.draft().clone();
    let move_to = |ms| json!({"op":"retime","phase":"greeter","ms":ms});
    doc.edit(0, &move_to(6500))?;
    assert_eq!(doc.draft()["phases"][2]["start_ms"], 6500);
    let edited = doc.draft().clone();
    for ms in [3000, 3999, 7001, 8000, -1] {
        assert!(doc.edit(0, &move_to(ms)).is_err());
        assert_eq!(doc.draft(), &edited);
    }
    doc.edit(0, &json!({"op":"undo"}))?;
    assert_eq!(doc.draft(), &original);
    doc.edit(0, &json!({"op":"redo"}))?;
    assert_eq!(doc.draft(), &edited);
    doc.edit(0, &json!({"op":"retime","phase":"greeter","ms":5000}))?;
    assert_eq!(doc.draft(), &original);
    Ok(())
}

#[test]
fn retimed_blend_begins_at_new_boundary() -> io::Result<()> {
    let phases =
        json!([{"type":"solid"},{"type":"solid","start_ms":4000,"effect":"crossfade","ms":800}]);
    let draft = json!({"phases":phases});
    let history = journey::history(&draft)?;
    let visible = |ms| super::scene::contributing(&draft, ms, 800, &history);
    assert!(visible(3999.)?.eq([0]));
    assert!(visible(4400.)?.eq([0, 1]));
    assert!(visible(4800.)?.eq([1]));
    Ok(())
}

#[test]
fn chrome_and_failed_attempts_are_scoped_to_each_prompt() -> io::Result<()> {
    let mut doc = Document::open(None)?;
    for (i, phase) in PHASES.into_iter().enumerate() {
        let cmd = |mode: &str| json!({"op":"chrome","phase":phase,"mode":mode});
        doc.edit(0, &cmd("on"))?;
        let result = doc.edit(0, &cmd("failure"));
        assert_eq!(result.is_ok(), matches!(phase, "luks" | "greeter" | "lock"));
        assert!(doc.edit(0, &cmd("other")).is_err());
        assert_eq!(
            doc.draft()["phases"][i]["chrome"],
            if result.is_ok() { "failure" } else { "on" }
        );
    }
    doc.edit(0, &json!({"op":"chrome","phase":"greeter","mode":"off"}))?;
    assert!(doc.draft()["phases"][2]["chrome"].is_null());
    assert_eq!(doc.draft()["phases"][1]["chrome"], "failure");
    Ok(())
}

#[test]
fn retimed_turns_preserve_real_elapsed_time() -> io::Result<()> {
    let mut doc = Document::open(None)?;
    let initial = doc.inspect(0);
    assert_eq!(initial["transitions"][1], json!([]));
    assert_eq!(initial["transitions"][3], json!([[8000., 11000.]]));
    doc.edit(0, &json!({"op":"retime","phase":"greeter","ms":6500}))?;
    let status = doc.inspect(2);
    assert_eq!(status["transitions"][2], json!([[6500., 8000.]]));
    assert_eq!(status["transitions"][3], json!([[8000., 12500.]]));
    Ok(())
}

#[test]
fn journey_branch_is_a_reversible_document_edit() -> io::Result<()> {
    let mut doc = Document::open(None)?;
    let original = doc.draft().clone();
    doc.edit(3, &json!({"op":"record","action":"lock","ms":10001.25}))?;
    let fork = doc.draft().clone();
    assert_eq!(fork["journeys"]["paths"][0]["events"][5]["ms"], 16000.);
    assert_eq!(fork["journeys"]["paths"][1]["events"][4]["ms"], 10001.25);
    assert!(
        doc.edit(4, &json!({"op":"record","action":"login","ms":12000}))
            .is_err()
    );
    assert_eq!(doc.draft(), &fork);
    doc.edit(4, &json!({"op":"undo"}))?;
    assert_eq!(doc.draft(), &original);
    doc.edit(3, &json!({"op":"redo"}))?;
    assert_eq!(doc.draft(), &fork);
    Ok(())
}

#[test]
fn undo_stores_only_the_changed_tail_for_recordings_and_branches() {
    let mut live = json!([{"events":[0,1,2,3]}]);
    for next in [
        json!([{"events":[0,1,2,3,4]}]),
        json!([{"events":[0,1,2,3,4]},{"events":[0]}]),
    ] {
        fn copies_array(change: &Change) -> bool {
            match change {
                Change::Field(_, items) | Change::Item(_, items) => items.iter().any(copies_array),
                Change::Replace(Value::Array(_)) => true,
                _ => false,
            }
        }
        let mut delta = Change::between(&live, &next);
        assert!(!delta.iter().any(copies_array));
        let mut current = next.clone();
        Change::exchange(&mut delta, &mut current);
        assert_eq!(current, live);
        Change::exchange(&mut delta, &mut current);
        assert_eq!(current, next);
        live = next;
    }
}

#[test]
fn duration_only_preserves_the_existing_ramp() -> io::Result<()> {
    let mut doc = Document::simulator(None)?;
    doc.edit(
        3,
        &json!({"op":"turn","phase":"desktop","ms":500,"delay_ms":125,"easing":"smoothstep"}),
    )?;
    doc.edit(3, &json!({"op":"turn","phase":"desktop","ms":800}))?;
    let target = &doc.draft()["controls"]["hexrain"]["phases"]["desktop"]["stage"];
    assert_eq!(target["delay_ms"], 125);
    assert_eq!(target["easing"], "smoothstep");
    assert_eq!(target["duration_ms"], 800);
    Ok(())
}

#[test]
fn native_resume_in_a_mixed_draft_keeps_the_resolved_desktop() -> io::Result<()> {
    let mut doc = Document::open(None)?;
    doc.edit(3, &json!({"op":"set","phase":"desktop","key":"stage","value":2,"duration_ms":700,"delay_ms":30,"easing":"smoothstep"}))?;
    doc.edit(4, &json!({"op":"record","action":"unlock","ms":15000}))?;
    assert_eq!(doc.inspect(5)["values"]["stage"], 2);
    doc.edit(5, &json!({"op":"turn","phase":"unlock","ms":900}))?;
    let turn = &doc.draft()["controls"]["hexrain"]["phases"]["unlock"]["stage"];
    assert_eq!(turn["value"], 2);
    assert_eq!(turn["delay_ms"], 30);
    assert_eq!(turn["easing"], "smoothstep");
    doc.edit(5, &json!({"op":"turn","phase":"unlock","ms":null}))?;
    assert_eq!(doc.inspect(5)["values"]["stage"], 2);
    doc.edit(5, &json!({"op":"scenario","name":"Main"}))?;
    assert_eq!(doc.inspect(5)["values"]["stage"], 3);
    Ok(())
}
