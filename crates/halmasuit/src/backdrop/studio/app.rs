//! One revision stream for attached clients, transport, console and widgets.
use super::{
    super::Layout,
    audition::{Clip, Selection},
    commands,
    completion::Completion,
    document::{Document, field},
    ipc::{Request, Server},
    isolation,
    jobs::Jobs,
    journey,
    metrics::Metrics,
    scene::Scene,
    transport::Clock,
    ui::Ui,
    window,
};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

pub fn open(path: Option<&Path>) -> io::Result<()> {
    let doc = Document::simulator(path)?;
    window::run(move |renderer| Ok(Box::new(App::new(doc, renderer)?)))
}

impl App {
    fn new(
        mut doc: Document,
        mut renderer: smithay::backend::renderer::gles::GlesRenderer,
    ) -> io::Result<Self> {
        let metrics = Metrics::new(&mut renderer)?;
        let scene = Scene::new(renderer)?;
        crate::audit_renderer()?;
        let server = Server::bind().map_err(io::Error::other)?;
        let mut clock = Clock::default();
        clock.sync(doc.draft());
        clock.seek(journey::cursor(doc.draft()));
        doc.follow(&clock);
        doc.watch_active(clock.index());
        let details = doc.inspect(clock.index());
        Ok(Self {
            server,
            doc,
            clock,
            metrics,
            scene,
            details,
            ui: Ui::default(),
            clip: None,
            failed_preview: None,
            jobs: Jobs::default(),
            layout: Layout::new((960, 540), 1)?,
            hz: 120,
            monitor: true,
            revision: 1,
            rendered: 0,
            frame: 0,
            attempt: 0,
            last_swap: None,
            swap_ns: None,
            source: Value::Null,
            rendered_assets: Value::Null,
            rendered_layout: Value::Null,
            reload_error: None,
            viewport: None,
            sampled: Value::Null,
            export_reply: None,
            start_reply: None,
            profiling: false,
            rendered_ms: None,
            diagnostic: None,
            job: Value::Null,
            message: String::new(),
            draw_state: Draw::Pending,
            last: Instant::now(),
            delayed: Duration::ZERO,
            check: Instant::now(),
            close: Close::Open,
        })
    }
}

#[derive(PartialEq, Eq)]
enum Draw {
    Idle,
    Pending,
    WaitingForVideo,
}

impl Draw {
    // Retry a late batch at one timestamp so slow decoders can make
    // progress. The following tick includes the full playback interval.
    fn playback_elapsed(&self, delayed: &mut Duration, elapsed: Duration) -> Option<Duration> {
        *delayed += elapsed;
        (*self != Self::WaitingForVideo).then(|| std::mem::take(delayed))
    }
}

enum Close {
    Open,
    Confirm,
    Closing(Instant),
}

struct Viewport {
    writer: std::thread::JoinHandle<io::Result<()>>,
    reply: Option<(Request, Value)>,
}

fn watched_path(details: &Value) -> Option<&str> {
    let id = details["asset_id"].as_str()?;
    details["draft"]["assets"][id]["path"].as_str()
}

fn rendered_assets<'a>(draft: &Value, ids: impl Iterator<Item = &'a str>) -> Value {
    let mut assets = json!({});
    for id in ids {
        let asset = &draft["assets"][id];
        if !asset.is_null() {
            assets[id] = json!({"name":asset["name"],"path":asset["path"],"type":asset["type"]});
        }
    }
    assets
}

struct App {
    server: Server,
    doc: Document,
    clock: Clock,
    layout: Layout,
    hz: u16,
    metrics: Metrics,
    monitor: bool,
    scene: Scene,
    ui: Ui,
    clip: Option<Clip>,
    failed_preview: Option<Selection>,
    jobs: Jobs,
    revision: u64,
    rendered: u64,
    frame: u64,
    attempt: u64,
    last_swap: Option<Instant>,
    swap_ns: Option<u128>,
    source: Value,
    rendered_assets: Value,
    rendered_layout: Value,
    reload_error: Option<String>,
    viewport: Option<Viewport>,
    sampled: Value,
    export_reply: Option<Request>,
    start_reply: Option<(Request, Value)>,
    profiling: bool,
    rendered_ms: Option<f64>,
    diagnostic: Option<String>,
    job: Value,
    details: Value,
    message: String,
    draw_state: Draw,
    last: Instant,
    delayed: Duration,
    check: Instant,
    close: Close,
}

fn checked_command(
    cmd: &Value,
    revision: u64,
    closing: bool,
) -> io::Result<std::borrow::Cow<'_, Value>> {
    use std::borrow::Cow;
    if closing {
        return Err(io::Error::other("Studio window closing"));
    }
    let check = |command: &Value| {
        if command.get("revision").is_some_and(|n| n != revision) {
            return Err(io::Error::other("stale revision, request status again"));
        }
        Ok(())
    };
    check(cmd)?;
    if cmd["op"] != "console" {
        return Ok(Cow::Borrowed(cmd));
    }
    let line = field(cmd, "line")?.trim();
    let args = if line.starts_with('{') {
        vec![line.to_owned()]
    } else {
        shlex::split(line).ok_or_else(|| io::Error::other("unfinished quote or escape"))?
    };
    let parsed = commands::parse(&args)?;
    check(&parsed)?;
    Ok(Cow::Owned(parsed))
}

impl App {
    fn update_status(&mut self) {
        let state = self.clock.status();
        if self.job["busy"] == true {
            self.job["preparing"] = json!(self.jobs.preparing());
        }
        let mut metrics = self.metrics.status();
        if !self.monitor {
            metrics = json!({"renderer":metrics["renderer"],"disabled":true,
                "software":metrics["software"],"render_node":metrics["render_node"]});
        }
        metrics["swap_ns"] = json!(self.swap_ns);
        metrics["swap_source"] = json!("Wayland EGL buffer swaps");
        let info = json!({"target":self.server.target(),"revision":self.revision,
            "rendered_revision":self.rendered,"rendered_source":self.source,
            "rendered_ms":self.rendered_ms,"frame":self.frame,
            "rendered_assets":self.rendered_assets,"rendered_layout":self.rendered_layout,
            "sampled":self.sampled,"profiling":self.profiling,
            "width":self.layout.width,"height":self.layout.height,"heads":self.layout.heads,
            "hz":self.hz,"monitor":self.monitor,"metrics":metrics,"busy":self.jobs.busy(),
            "job":self.job,"diagnostic":self.diagnostic.as_ref().or(self.reload_error.as_ref()),"reload_error":self.reload_error,"message":self.message});
        // Keep the document and shader strings in place across UI passes.
        // Only a wire reply needs an owned copy of the resulting object.
        if let Value::Object(map) = &mut self.details {
            for fields in [info, state] {
                if let Value::Object(fields) = fields {
                    map.extend(fields);
                }
            }
        }
    }
    fn refresh(&mut self) {
        self.clock.sync(self.doc.draft());
        self.doc.follow(&self.clock);
        self.doc.watch_active(self.clock.index());
        let next = self.doc.inspect(self.clock.index());
        if self.details["active"] != next["active"]
            || watched_path(&self.details) != watched_path(&next)
        {
            self.reload_error = None;
        }
        self.details = next;
    }
    fn changed(&mut self) {
        self.revision += 1;
        self.draw_state = Draw::Pending;
        self.refresh();
    }
    fn dimensions(&mut self, cmd: &Value) -> io::Result<()> {
        let read = |k: &str, old: u16| -> io::Result<u16> {
            cmd.get(k).map_or(Ok(old), |n| {
                serde_json::from_value(n.clone()).map_err(io::Error::other)
            })
        };
        let hz = read("hz", self.hz)?;
        if hz == 0 {
            return Err(io::Error::other("refresh must be positive"));
        }
        let size = (
            read("width", self.layout.width)?,
            read("height", self.layout.height)?,
        );
        self.layout = Layout::new(size, read("heads", self.layout.heads)?)?;
        self.hz = hz;
        Ok(())
    }
    fn dispatch(&mut self, cmd: &Value) -> io::Result<Value> {
        let command = checked_command(cmd, self.revision, matches!(self.close, Close::Closing(_)))?;
        self.apply(&command)
    }
    fn viewport(&mut self, cmd: &Value) -> io::Result<Value> {
        if self.frame == 0 {
            return Err(io::Error::other("no rendered frame"));
        }
        if self.viewport.is_some() {
            return Err(io::Error::other("viewport write in progress"));
        }
        let path = std::path::PathBuf::from(field(cmd, "path")?);
        let pixels = {
            let _lease = isolation::capture()?;
            self.scene.readback()?
        };
        let writer = std::thread::Builder::new()
            .name("studio-viewport".into())
            .spawn(move || {
                pixels
                    .save_with_format(path, image::ImageFormat::Png)
                    .map_err(io::Error::other)
            })?;
        self.viewport = Some(Viewport {
            writer,
            reply: None,
        });
        Ok(json!({"frame":self.frame,"rendered_revision":self.rendered,
                    "rendered_ms":self.rendered_ms,"rendered_layout":self.rendered_layout,
                    "rendered_source":self.source,"rendered_assets":self.rendered_assets}))
    }

    fn edit_journey(&mut self, cmd: &Value) -> io::Result<()> {
        let mut edit = cmd.clone();
        if cmd["op"] == "record" {
            let advance = cmd.get("ms").is_none();
            if advance {
                edit["ms"] = json!(self.clock.ms);
            }
            edit["advance"] = json!(advance);
        }
        self.doc.edit(self.clock.index(), &edit)?;
        self.clock.seek(journey::cursor(self.doc.draft()));
        self.delayed = Duration::ZERO;
        Ok(())
    }

    fn apply(&mut self, cmd: &Value) -> io::Result<Value> {
        let op = field(cmd, "op")?;
        let mut result = Value::Null;
        match op {
            "status" | "stats" => {
                return Ok(json!({"revision":self.revision,"ms":self.clock.ms,"frame":self.frame}));
            }
            "resolve" => return Ok(self.details["values"].clone()),
            "describe" => return Ok(self.details["manifest"].clone()),
            "viewport" => return self.viewport(cmd),
            "export" | "capture" | "profile" | "sweep" | "compare" => {
                if op == "export" && cmd.get("backend").is_some_and(|v| v != "halmasuit") {
                    return Err(io::Error::other("supported backend: halmasuit"));
                }
                self.update_status();
                self.jobs.start_with_inputs(
                    self.doc.draft(),
                    &self.details,
                    cmd,
                    self.scene.inputs(),
                )?;
                self.job = json!({"busy":true,"op":op});
                return Ok(Value::Null);
            }
            "cancel" => {
                self.jobs.cancel();
                return Ok(Value::Null);
            }
            "replay" => {
                let index = |k: &str| serde_json::from_value(cmd[k].clone());
                let (draft, state, inputs) = self.jobs.replay(index("point")?, index("index")?)?;
                self.doc.replace(draft)?;
                self.dimensions(&state)?;
                self.scene.replay(inputs);
                self.clock.sync(self.doc.draft());
                self.clock.playing = false;
                self.clock
                    .seek(serde_json::from_value(state["ms"].clone())?);
            }
            "save" => {
                self.doc.save(cmd["path"].as_str())?;
                self.refresh();
                return Ok(Value::Null);
            }
            "open" | "close" => {
                if self.export_reply.is_some() || self.exporting() {
                    return Err(io::Error::other("cancel or finish export first"));
                }
                if (self.doc.dirty() || self.ui.pending()) && cmd["discard"] != true {
                    return Err(io::Error::other("save edits first or explicitly discard"));
                }
                if op == "close" {
                    self.cancel_start_reply();
                    self.close = Close::Closing(Instant::now());
                    return Ok(Value::Null);
                }
                self.doc = Document::open(Some(Path::new(field(cmd, "path")?)))?;
                self.clock.seek(journey::cursor(self.doc.draft()));
                self.ui.reset_document();
                self.cancel_start_reply();
                self.jobs.reset();
                self.job = Value::Null;
                self.close = Close::Open;
                self.clock.playing = false;
            }
            "layout" => self.dimensions(cmd)?,
            "monitor" => self.monitor = serde_json::from_value(cmd["value"].clone())?,
            "restart" | "toggle_chrome" | "play" | "pause" | "reverse" | "seek" | "cue"
            | "loop" | "step" | "speed" | "audition" => {
                let index = self.clock.prefix().len();
                self.clock.apply(cmd, self.hz)?;
                if !matches!(op, "toggle_chrome" | "speed" | "loop") {
                    self.ui.follow();
                }
                self.delayed = Duration::ZERO;
                self.transport_changed(index);
                return Ok(Value::Null);
            }
            "record" | "new_scenario" | "scenario" | "retime_event" => {
                self.edit_journey(cmd)?;
            }
            "get" => return self.doc.edit(self.clock.index(), cmd),
            _ => result = self.doc.edit(self.clock.index(), cmd)?,
        }
        if matches!(op, "open" | "relink" | "reload" | "replay") {
            self.reload_error = None;
        }
        if matches!(op, "open" | "relink" | "reload")
            || (op == "import" && matches!(cmd["type"].as_str(), Some("video" | "image")))
        {
            self.scene.invalidate_media();
        }
        if matches!(
            op,
            "scenario" | "new_scenario" | "record" | "retime_event" | "replay" | "open"
        ) {
            self.ui.follow();
        }
        self.reset_preview();
        self.changed();
        Ok(result)
    }
    fn transport_changed(&mut self, previous: usize) {
        if previous == self.clock.prefix().len() {
            self.revision += 1;
            self.draw_state = Draw::Pending;
        } else {
            self.changed();
        }
    }
    fn exporting(&self) -> bool {
        self.jobs.busy() && self.job["op"] == "export"
    }
    fn draw(&mut self, completion: &Completion) {
        if self.jobs.blocks_scene() || self.draw_state == Draw::Idle {
            return;
        }
        let lease = match isolation::live() {
            Ok(Some(lease)) => lease,
            Ok(None) => return,
            Err(error) => {
                self.diagnostic = Some(error.to_string());
                self.clock.playing = false;
                return;
            }
        };
        self.attempt += 1;
        if self.monitor {
            self.metrics.begin(
                self.scene.renderer(),
                self.attempt,
                [
                    self.layout.width,
                    self.layout.height,
                    self.layout.heads,
                    self.hz,
                ],
            );
        }
        let dims = [self.layout.width, self.layout.height, self.layout.heads].map(u32::from);
        let result = self.scene.render(
            self.doc.draft(),
            self.clock.ms,
            dims,
            false,
            self.clock.history(),
        );
        if self.monitor {
            self.metrics
                .end(self.scene.renderer(), self.revision, result.is_ok());
        }
        // Scene::render already published the new front textures on success.
        // Completion diagnostics must never relabel them as the old frame.
        completion.scene(self.scene.renderer(), lease);
        self.draw_state = Draw::Idle;
        match result {
            Ok(()) => {
                self.frame = self.attempt;
                self.rendered = self.revision;
                self.rendered_ms = Some(self.clock.ms);
                self.source = self.scene.rendered_source();
                self.rendered_assets = rendered_assets(self.doc.draft(), self.scene.rendered_ids());
                self.rendered_layout = json!({"width":self.layout.width,"height":self.layout.height,
                    "heads":self.layout.heads,"hz":self.hz});
                self.sampled = self.scene.sampled();
                self.diagnostic = None;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.draw_state = Draw::WaitingForVideo;
            }
            Err(e) => {
                self.diagnostic = Some(e.to_string());
                self.clock.playing = false;
            }
        }
    }
    fn reset_preview(&mut self) {
        self.clip = None;
        self.failed_preview = None;
    }
    fn preview_pending(&self) -> bool {
        self.ui
            .selection()
            .is_some_and(|selection| self.failed_preview != Some(selection))
    }
    fn audition(&mut self, completion: &Completion, elapsed: Duration) -> io::Result<()> {
        if self.jobs.blocks_scene() {
            return Ok(());
        }
        let Some(selection) = self.ui.selection() else {
            self.reset_preview();
            self.scene.clear_audition();
            return Ok(());
        };
        if self.failed_preview == Some(selection) {
            return Ok(());
        }
        self.failed_preview = None;
        let Some(lease) = isolation::live()? else {
            return Ok(());
        };
        let draft = self.doc.draft();
        if self.clip.as_ref().is_none_or(|c| c.selection != selection) {
            self.scene.clear_audition();
            self.clip = Some(Clip::new(draft, selection)?);
        }
        let clip = self.clip.as_mut().expect("selected preview");
        clip.tick(elapsed);
        let dims = [self.layout.width, self.layout.height, self.layout.heads].map(u32::from);
        let result = self.scene.audition(draft, &clip.history, clip.ms(), dims);
        completion.scene(self.scene.renderer(), lease);
        clip.waiting = result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock);
        if clip.waiting {
            return Ok(());
        }
        result
    }
    fn advance(&mut self, completion: &Completion) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last);
        self.last = now;
        let paused = self.profiling;
        self.profiling = match isolation::live() {
            Ok(lease) => lease.is_none(),
            Err(e) => {
                self.diagnostic = Some(e.to_string());
                self.clock.playing = false;
                false
            }
        };
        if !self.clock.playing {
            self.delayed = Duration::ZERO;
        } else if !paused
            && !self.profiling
            && !self.jobs.blocks_scene()
            && let Some(elapsed) = self.draw_state.playback_elapsed(&mut self.delayed, elapsed)
        {
            let i = self.clock.prefix().len();
            self.clock.tick(elapsed);
            if self.clock.prefix().len() != i {
                self.changed();
            }
            self.draw_state = Draw::Pending;
        }
        let report = self.jobs.poll();
        // Acknowledge attached captures and measurements only after
        // input preparation. Keep the original revision/frame in the
        // reply even if another client has since changed the document.
        if !self.jobs.preparing()
            && let Some((request, mut reply)) = self.start_reply.take()
        {
            reply["job"]["preparing"] = json!(false);
            request.reply(reply);
        }
        if let Some(report) = report {
            self.job = report;
            if self.job["op"] == "export" {
                self.finish_export();
            }
            self.server
                .publish(json!({"op":"job","job":self.job,"revision":self.revision}));
        }
        if self.check.elapsed() >= Duration::from_millis(150) {
            self.check = now;
            match self.doc.changed_on_disk(self.clock.index()) {
                Ok(true) => {
                    self.reload_error = None;
                    self.reset_preview();
                    self.changed();
                }
                Err(e) => self.reload_error = Some(e.to_string()),
                Ok(false) => {}
            }
        }
        if self
            .viewport
            .as_ref()
            .is_some_and(|v| v.writer.is_finished())
        {
            let write = self.viewport.take().expect("finished viewport");
            let result = write
                .writer
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("viewport worker panicked")));
            if let Some((request, mut snapshot)) = write.reply {
                if let Err(error) = result {
                    snapshot["error"] = json!(error.to_string());
                    snapshot["result"] = Value::Null;
                }
                request.reply(snapshot);
            } else if let Err(error) = result {
                self.message = error.to_string();
            }
        }
        self.draw(completion);
        if let Err(e) = self.audition(completion, elapsed) {
            self.failed_preview = self.ui.selection();
            self.clip = None;
            self.scene.clear_audition();
            self.message = format!("Lifecycle preview · {e}");
        }
    }
    fn cancel_start_reply(&mut self) {
        if let Some((request, mut reply)) = self.start_reply.take() {
            self.jobs.cancel();
            reply["error"] = json!("Studio document closed during input preparation");
            request.reply(reply);
        }
    }
    fn finish_export(&mut self) {
        self.update_status();
        let mut reply = self.details.clone();
        if let Some(error) = self.job["error"].as_str() {
            reply["error"] = json!(error);
            self.message = error.to_owned();
        } else {
            reply["result"] = self.job.clone();
            self.message = format!(
                "Exported r{} to {}",
                self.job["revision"], self.job["module"]
            );
            if self.job["revision"] == self.revision {
                self.details["initrd_assets"] = self.job["initrdAssets"].clone();
            }
        }
        if let Some(request) = self.export_reply.take() {
            request.reply(reply);
        }
    }
    fn close_dialog(&mut self, ctx: &egui::Context) {
        if matches!(self.close, Close::Confirm) {
            egui::Window::new("Unsaved work")
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label("Save your draft in Config or discard all changes.");
                    if ui.button("Keep editing").clicked() {
                        self.close = Close::Open;
                    }
                    if ui
                        .add_enabled(
                            !self.exporting() && self.export_reply.is_none(),
                            egui::Button::new("Discard and close"),
                        )
                        .clicked()
                    {
                        self.cancel_start_reply();
                        self.close = Close::Closing(Instant::now());
                    }
                });
        }
        if let Close::Closing(start) = self.close
            && self.viewport.is_none()
            && start.elapsed() > Duration::from_millis(100)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
impl window::App for App {
    fn profiling(&self) -> bool {
        self.profiling
    }
    fn textures(&self) -> Vec<u32> {
        let mut textures = self.scene.textures();
        textures.extend(self.scene.audition_textures());
        textures
    }
    fn swapped(&mut self) {
        let now = Instant::now();
        self.swap_ns = self
            .last_swap
            .replace(now)
            .map(|t| now.duration_since(t).as_nanos());
    }
    fn close_requested(&mut self) -> bool {
        if self.exporting() {
            self.message = "Cancel or finish export before closing".into();
            return false;
        }
        if matches!(self.close, Close::Closing(_)) {
            return false;
        }
        if self.doc.dirty() || self.ui.pending() {
            self.close = Close::Confirm;
            return false;
        }
        self.cancel_start_reply();
        if self.viewport.is_some() {
            self.close = Close::Closing(Instant::now());
            return false;
        }
        true
    }
    fn needs_redraw(&self) -> bool {
        self.clock.playing
            || self.preview_pending()
            || self.draw_state != Draw::Idle
            || matches!(self.close, Close::Closing(_))
    }
    fn completion_error(&mut self, error: io::Error) {
        self.diagnostic = Some(format!("GPU completion failed: {error}"));
        self.clock.playing = false;
    }
    fn prepare(&mut self, completion: &Completion) -> bool {
        let old = (
            self.frame,
            self.revision,
            self.jobs.busy(),
            self.diagnostic.clone(),
            self.reload_error.clone(),
            self.failed_preview,
        );
        self.advance(completion);
        let mut repaint = old
            != (
                self.frame,
                self.revision,
                self.jobs.busy(),
                self.diagnostic.clone(),
                self.reload_error.clone(),
                self.failed_preview,
            );
        if let Some(req) = self.server.next() {
            let busy = self.jobs.busy();
            let exporting = self.exporting();
            let writing = self.viewport.is_some();
            let revision = self.revision;
            let result = self.dispatch(&req.command);
            if result.is_ok() && !exporting && self.exporting() {
                self.export_reply = Some(req);
                return true;
            }
            // A read-only command must reply against the exact frame seen
            // by dispatch, even when a decoder becomes ready during readback.
            if self.revision != revision {
                self.draw(completion);
            }
            repaint |= !matches!(
                req.command["op"].as_str(),
                Some("status" | "stats" | "viewport" | "get" | "describe" | "resolve")
            );
            self.update_status();
            let mut reply = self.details.clone();
            match result {
                Ok(value) => reply["result"] = value,
                Err(e) => reply["error"] = json!(e.to_string()),
            }
            if !busy && reply["job"]["preparing"] == true {
                self.start_reply = Some((req, reply));
            } else if !writing && let Some(write) = self.viewport.as_mut() {
                write.reply = Some((req, reply));
            } else {
                req.reply(reply);
            }
        }
        repaint
    }
    fn update(&mut self, root: &mut egui::Ui, textures: &[egui::TextureId]) {
        self.update_status();
        let status = &self.details;
        self.server.publish(
            json!({"op":"frame","frame":self.frame,"revision":self.revision,
            "rendered_revision":self.rendered,"rendered_ms":self.rendered_ms,
            "ms":self.clock.ms,"metrics":status["metrics"],
            "busy":self.jobs.busy(),"diagnostic":status["diagnostic"],"rendered_layout":self.rendered_layout}),
        );
        if matches!(self.close, Close::Closing(_)) {
            self.close_dialog(root.ctx());
            return;
        }
        for cmd in self.ui.show(root, textures, status) {
            let result = self.dispatch(&cmd);
            if result.is_ok() && cmd["op"] == "source" {
                self.ui.source_applied(&self.details);
            }
            self.message = match result {
                Ok(Value::Null) => format!(
                    "{} · r{}",
                    cmd["op"].as_str().unwrap_or_default(),
                    self.revision
                ),
                Ok(v) => v.to_string(),
                Err(e) => e.to_string(),
            };
        }
        self.close_dialog(root.ctx());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_identity_does_not_resolve_through_reused_id() {
        let mut draft = json!({"assets":{"file-1":{"type":"shader","name":"sky","path":"/a.glsl","text":"old"}}});
        let identity = rendered_assets(&draft, ["file-1"].into_iter());
        draft["assets"]["file-1"]["path"] = json!("/b.glsl");
        assert_eq!(identity["file-1"]["path"], "/a.glsl");
        assert!(identity["file-1"].get("text").is_none());
    }

    #[test]
    fn completion_error_keeps_published_frame_and_monitored_attempt() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        use window::App as _;

        // The live server and leases both use the process runtime directory.
        const CHILD: &str = "HALMASUIT_TEST_FRAME_IDENTITY";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir()?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .arg("completion_error_keeps_published_frame_and_monitored_attempt")
                .env(CHILD, "1")
                .env("XDG_RUNTIME_DIR", dir.path())
                .status()?;
            assert!(status.success());
            return Ok(());
        }

        let path = super::super::ipc::directory()
            .map_err(io::Error::other)?
            .join("sky.glsl");
        std::fs::write(
            &path,
            "void mainImage(out vec4 c, in vec2 p) { c=vec4(1.0); }",
        )?;
        let mut renderer = crate::studio_gl::preview_renderer()?;
        let completion = Completion::new(&mut renderer)?;
        let mut app = App::new(Document::open(Some(&path))?, renderer)?;
        app.dispatch(&json!({"op":"layout","width":64,"height":48,"heads":2}))?;
        for monitor in [false, true] {
            app.dispatch(&json!({"op":"monitor","value":monitor}))?;
            let previous = app.frame;
            app.draw(&completion);
            app.completion_error(io::Error::other("fence failed"));
            app.update_status();
            let state = &app.details;
            assert_eq!(state["frame"], previous + 1);
            assert_eq!(state["rendered_revision"], state["revision"]);
            assert_eq!(state["rendered_ms"], state["ms"]);
            assert_eq!(state["rendered_layout"]["heads"], 2);
            assert_eq!(state["rendered_source"], app.scene.rendered_source());
            assert_eq!(app.textures().len(), 2);
            if monitor {
                assert_eq!(state["metrics"]["frame"], state["frame"]);
                assert_eq!(state["metrics"]["success"], true);
            }
            assert!(!app.clock.playing);
            assert!(
                state["diagnostic"]
                    .as_str()
                    .unwrap()
                    .contains("fence failed")
            );
        }
        failed_audition_stops_until_edit(&mut app, &completion, &path)
    }

    fn failed_audition_stops_until_edit(
        app: &mut App,
        completion: &Completion,
        path: &Path,
    ) -> io::Result<()> {
        use window::App as _;
        // A shader file is readable but cannot be decoded as a movie.
        app.dispatch(&json!({"op":"import","phase":"desktop","type":"video","path":path}))?;
        app.update_status();
        app.ui.open_lifecycle(&app.details);
        assert!(app.preview_pending());
        let start = Instant::now();
        while app.failed_preview.is_none() {
            assert!(start.elapsed() < Duration::from_secs(10), "{}", app.message);
            app.advance(completion);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.message.contains("Lifecycle preview"));
        app.advance(completion);
        assert!(!app.needs_redraw());
        assert!(app.clip.is_none());
        app.dispatch(&json!({"op":"undo"}))?;
        assert!(app.preview_pending());
        Ok(())
    }

    #[test]
    fn video_retries_keep_elapsed_time_until_the_first_new_draw() {
        let mut delayed = Duration::ZERO;
        let tick = Duration::from_millis(25);
        for _ in 0..4 {
            assert_eq!(
                Draw::WaitingForVideo.playback_elapsed(&mut delayed, tick),
                None
            );
        }
        assert_eq!(
            Draw::Idle.playback_elapsed(&mut delayed, tick),
            Some(5 * tick)
        );
        assert_eq!(Draw::Idle.playback_elapsed(&mut delayed, tick), Some(tick));
    }

    #[test]
    fn console_preserves_paths_and_checks_json_revision() -> io::Result<()> {
        let cmd = json!({"op":"import","type":"image","path":"/tmp/Blue Sky.png","revision":3});
        for line in [
            cmd.to_string(),
            r#"import image "/tmp/Blue Sky.png" --revision 3"#.into(),
        ] {
            let console = json!({"op":"console","line":line});
            assert_eq!(checked_command(&console, 3, false)?.as_ref(), &cmd);
            assert!(checked_command(&console, 4, false).is_err());
        }
        Ok(())
    }

    #[test]
    fn console_and_direct_commands_share_revision_and_close_checks() {
        let console = json!({"op":"console","line":"seek 5 --revision 3"});
        for cmd in [console, json!({"op":"seek","ms":5000,"revision":3})] {
            assert_eq!(checked_command(&cmd, 3, false).unwrap()["op"], "seek");
            assert!(checked_command(&cmd, 4, false).is_err());
            assert!(checked_command(&cmd, 3, true).is_err());
        }
    }
}
