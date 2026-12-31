//! One revision stream for attached clients, transport, console and widgets.
use super::{
    super::Layout,
    commands,
    document::{Document, field},
    export,
    ipc::Server,
    jobs::Jobs,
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
    let mut doc = Document::open(path)?;
    window::run(move |mut renderer| {
        let metrics = Metrics::new(&mut renderer)?;
        let scene = Scene::new(renderer)?;
        crate::audit_renderer()?;
        let server = Server::bind().map_err(io::Error::other)?;
        let clock = Clock::default();
        doc.watch_active(clock.index());
        let details = doc.inspect(clock.index());
        Ok(Box::new(App {
            server,
            doc,
            clock,
            metrics,
            scene,
            details,
            ui: Ui::default(),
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
            rendered_ms: None,
            diagnostic: None,
            job: Value::Null,
            message: String::new(),
            redraw: true,
            last: Instant::now(),
            check: Instant::now(),
            exit: None,
            confirm: false,
        }))
    })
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
    jobs: Jobs,
    revision: u64,
    rendered: u64,
    frame: u64,
    attempt: u64,
    last_swap: Option<Instant>,
    swap_ns: Option<u128>,
    source: Value,
    rendered_ms: Option<f64>,
    diagnostic: Option<String>,
    job: Value,
    details: Value,
    message: String,
    redraw: bool,
    last: Instant,
    check: Instant,
    exit: Option<Instant>,
    confirm: bool,
}

impl App {
    fn status(&self) -> Value {
        let mut state = self.clock.status();
        let mut metrics = self.metrics.status();
        if !self.monitor {
            metrics = json!({"renderer":metrics["renderer"],"disabled":true});
        }
        metrics["swap_ns"] = json!(self.swap_ns);
        metrics["swap_source"] = json!("Wayland EGL buffer swaps");
        let info = json!({"target":self.server.target(),"revision":self.revision,
            "rendered_revision":self.rendered,"rendered_source":self.source,
            "rendered_ms":self.rendered_ms,"frame":self.frame,
            "width":self.layout.width,"height":self.layout.height,"heads":self.layout.heads,
            "hz":self.hz,"monitor":self.monitor,"metrics":metrics,"busy":self.jobs.busy(),
            "job":self.job,"diagnostic":self.diagnostic,"message":self.message});
        if let Value::Object(map) = &mut state {
            for fields in [&info, &self.details] {
                if let Value::Object(fields) = fields {
                    map.extend(fields.clone());
                }
            }
        }
        state
    }
    fn refresh(&mut self) {
        self.doc.watch_active(self.clock.index());
        self.details = self.doc.inspect(self.clock.index());
    }
    fn changed(&mut self) {
        self.revision += 1;
        self.redraw = true;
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
        if cmd.get("revision").is_some_and(|n| n != self.revision) {
            return Err(io::Error::other("stale revision, request status again"));
        }
        if cmd["op"] == "console" {
            let args = field(cmd, "line")?
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            self.apply(&commands::parse(&args)?)
        } else {
            self.apply(cmd)
        }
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
            "viewport" => {
                if self.frame == 0 {
                    return Err(io::Error::other("no rendered frame"));
                }
                self.scene.capture(Path::new(field(cmd, "path")?))?;
                return Ok(json!({"frame":self.frame,"rendered_revision":self.rendered}));
            }
            "capture" | "profile" | "sweep" | "compare" => {
                let status = self.status();
                self.jobs.start(self.doc.draft(), &status, cmd)?;
                self.job = json!({"busy":true,"op":op});
                return Ok(Value::Null);
            }
            "cancel" => {
                self.jobs.cancel();
                return Ok(Value::Null);
            }
            "replay" => {
                let index = |k: &str| serde_json::from_value(cmd[k].clone());
                let (draft, state) = self.jobs.replay(index("point")?, index("index")?)?;
                self.doc.replace(draft)?;
                self.dimensions(&state)?;
                self.clock
                    .seek(serde_json::from_value(state["ms"].clone())?);
            }
            "export" => {
                if cmd.get("backend").is_some_and(|v| v != "halmasuit") {
                    return Err(io::Error::other("supported backend: halmasuit"));
                }
                let report = export::write(self.doc.draft(), Path::new(field(cmd, "path")?))?;
                self.details["initrd_assets"] = report["initrdAssets"].clone();
                return Ok(report);
            }
            "save" => {
                self.doc.save(cmd["path"].as_str())?;
                self.refresh();
                return Ok(Value::Null);
            }
            "open" | "close" => {
                if (self.doc.dirty() || self.ui.pending()) && cmd["discard"] != true {
                    return Err(io::Error::other("save edits first or explicitly discard"));
                }
                if op == "close" {
                    self.exit = Some(Instant::now());
                    return Ok(Value::Null);
                }
                self.doc = Document::open(Some(Path::new(field(cmd, "path")?)))?;
                self.ui = Ui::default();
                self.jobs.cancel();
                self.clock.playing = false;
            }
            "layout" => self.dimensions(cmd)?,
            "monitor" => self.monitor = serde_json::from_value(cmd["value"].clone())?,
            "play" | "pause" | "reverse" | "seek" | "cue" | "loop" | "step" | "speed"
            | "audition" => self.clock.apply(cmd, self.hz)?,
            "get" => return self.doc.edit(self.clock.index(), cmd),
            _ => result = self.doc.edit(self.clock.index(), cmd)?,
        }
        self.changed();
        Ok(result)
    }
    fn draw(&mut self) {
        if self.jobs.busy() || !self.redraw {
            return;
        }
        self.attempt += 1;
        if self.monitor {
            self.metrics.begin(self.scene.renderer(), self.attempt);
        }
        let dims = [self.layout.width, self.layout.height, self.layout.heads].map(u32::from);
        let result = self
            .scene
            .draw(self.doc.draft(), self.clock.ms, dims, false);
        if self.monitor {
            self.metrics.end(self.scene.renderer());
        }
        self.redraw = false;
        match result {
            Ok(()) => {
                self.frame = self.attempt;
                self.rendered = self.revision;
                self.rendered_ms = Some(self.clock.ms);
                self.source = self.details["active"].clone();
                self.diagnostic = None;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.redraw = true,
            Err(e) => {
                self.diagnostic = Some(e.to_string());
                self.clock.playing = false;
            }
        }
    }
    fn advance(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last);
        self.last = now;
        if !self.jobs.busy() && self.clock.playing {
            let i = self.clock.index();
            self.clock.tick(elapsed);
            if self.clock.index() != i {
                self.refresh();
            }
            self.redraw = true;
        }
        if let Some(report) = self.jobs.poll() {
            self.job = report;
            self.server
                .publish(json!({"op":"job","job":self.job,"revision":self.revision}));
        }
        if self.check.elapsed() >= Duration::from_millis(150) {
            self.check = now;
            match self.doc.changed_on_disk(self.clock.index()) {
                Ok(true) => self.changed(),
                Err(e) => self.diagnostic = Some(e.to_string()),
                Ok(false) => {}
            }
        }
        self.draw();
    }
    fn close_dialog(&mut self, ctx: &egui::Context) {
        if self.confirm {
            egui::Window::new("Unsaved work")
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label("Save your draft in Config or discard all changes.");
                    if ui.button("Keep editing").clicked() {
                        self.confirm = false;
                    }
                    if ui.button("Discard and close").clicked() {
                        self.exit = Some(Instant::now());
                    }
                });
        }
        if self
            .exit
            .is_some_and(|t| t.elapsed() > Duration::from_millis(100))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
impl window::App for App {
    fn textures(&self) -> Vec<u32> {
        self.scene.textures()
    }
    fn swapped(&mut self) {
        let now = Instant::now();
        self.swap_ns = self
            .last_swap
            .replace(now)
            .map(|t| now.duration_since(t).as_nanos());
    }
    fn close_requested(&mut self) -> bool {
        self.confirm = self.doc.dirty() || self.ui.pending();
        !self.confirm
    }
    fn prepare(&mut self) {
        self.advance();
        if let Some(req) = self.server.next() {
            let result = self.dispatch(&req.command);
            self.draw();
            let mut reply = self.status();
            match result {
                Ok(value) => reply["result"] = value,
                Err(e) => reply["error"] = json!(e.to_string()),
            }
            req.reply(reply);
        }
    }
    fn update(&mut self, root: &mut egui::Ui, textures: &[egui::TextureId]) {
        let status = self.status();
        self.server.publish(
            json!({"op":"frame","frame":self.frame,"revision":self.revision,
            "rendered_revision":self.rendered,"ms":self.clock.ms,"metrics":status["metrics"],
            "busy":self.jobs.busy(),"diagnostic":self.diagnostic}),
        );
        for cmd in self.ui.show(root, textures, &status) {
            self.message = match self.dispatch(&cmd) {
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
