//! One newline-delimited JSON command per private Unix connection.
//!
//! "watch" streams subsequent events, including {"op":"gap","dropped":N}
//! when a reader falls behind. On overflow, keep buffered job reports and
//! the latest frame in order. All socket I/O runs outside the UI thread.
use std::{
    collections::VecDeque,
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const TICK: Duration = Duration::from_millis(10);
const LIMIT: usize = 1024 * 1024;
const HISTORY: usize = 32;
const CLIENTS: usize = 32;
const WATCHERS: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn directory() -> Result<PathBuf> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("missing XDG_RUNTIME_DIR")?);
    private_directory(&runtime)
}

fn private_directory(runtime: &Path) -> Result<PathBuf> {
    let uid = fs::metadata("/proc/self")?.uid();
    let dir = runtime.join("halmasuit-studio");
    for path in [runtime, &dir] {
        if path == dir {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        let meta = path.symlink_metadata()?;
        ensure!(
            path.is_absolute()
                && meta.is_dir()
                && meta.uid() == uid
                && meta.mode() & 0o777 == 0o700,
            "expected a private Studio directory at {}",
            path.display()
        );
    }
    Ok(dir)
}

fn valid(target: &str) -> bool {
    target.len() == 16 && target.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn list() -> Result<Value> {
    targets(&directory()?)
}

// A private XDG_RUNTIME_DIR can be longer than sockaddr_un.sun_path.
// Keep the directory open through bind/connect, using its short Linux fd link.
fn endpoint<T>(
    dir: &Path,
    target: &str,
    call: impl FnOnce(PathBuf) -> io::Result<T>,
) -> io::Result<T> {
    use std::os::fd::AsRawFd;
    let parent = fs::File::open(dir)?;
    call(PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(target))
}

fn targets(dir: &Path) -> Result<Value> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if valid(&name)
            && entry.file_type()?.is_socket()
            && endpoint(dir, &name, UnixStream::connect).is_ok()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(json!({"targets":names}))
}

fn encode(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() < LIMIT, "Studio message too large");
    bytes.push(b'\n');
    Ok(bytes)
}

// Preserve the command acknowledgement even when the optional inspector
// snapshot does not fit a protocol frame. Never disconnect after a mutation.
fn response(mut value: Value) -> Result<Vec<u8>> {
    if let Ok(frame) = encode(&value) {
        return Ok(frame);
    }
    let fields = value.as_object_mut().context("invalid Studio reply")?;
    fields.remove("draft");
    fields.remove("source_text");
    fields.insert("compact".into(), Value::Bool(true));
    if let Ok(frame) = encode(&value) {
        return Ok(frame);
    }
    // Status is also how a watcher recovers a missed job event. Drop the
    // inspector before sacrificing any part of the worker report.
    let mut ack = json!({"target":value["target"], "frame":value["frame"],
        "revision":value["revision"],"rendered_revision":value["rendered_revision"],
        "rendered_ms":value["rendered_ms"],"ms":value["ms"],"busy":value["busy"],
        "compact":true,"result":value["result"],"error":value["error"]});
    // Keep Clock::status usable even when the expanded event log alone
    // exceeds a frame. The client needs these fields to choose its next action.
    for key in [
        "playing",
        "phase",
        "speed",
        "loop",
        "reverse",
        "chrome_visible",
        "legacy_cue",
        "end_ms",
        "event_index",
        "state",
        "prompt",
        "actions",
        "failures",
        "session",
    ] {
        if let Some(field) = value.get_mut(key) {
            ack[key] = field.take();
        }
    }
    if encode(&ack).is_err() {
        ack["result"] = Value::Null;
        ack["error"] = json!("Studio result exceeds the message limit");
    }
    if let Some(name) = value.get_mut("scenario") {
        ack["scenario"] = name.take();
    }
    ack["job"] = value["job"].take();
    if let Ok(frame) = encode_ack(&mut ack) {
        return Ok(frame);
    }
    if let Some(job) = ack["job"].as_object_mut() {
        // Keep the worker's own snapshot identity, even if the live draft
        // has advanced. A shortened failure must never look like success.
        job.retain(|key, _| {
            matches!(
                key.as_str(),
                "op" | "busy"
                    | "revision"
                    | "frame"
                    | "ms"
                    | "layout"
                    | "cancel_requested"
                    | "cancelled"
                    | "error"
            )
        });
        job.insert("compact".into(), Value::Bool(true));
        if let Some(Value::String(error)) = job.get_mut("error")
            && error.len() > 4096
        {
            error.truncate(error.floor_char_boundary(4096));
            error.push('…');
        }
        if let Ok(frame) = encode_ack(&mut ack) {
            return Ok(frame);
        }
    }
    ack["result"] = Value::Null;
    ack["error"] = json!("Studio result exceeds the message limit");
    encode_ack(&mut ack)
}

// A user-supplied scenario name can itself exceed a frame. Keep the
// command outcome and worker report intact when only the name won't fit.
fn encode_ack(ack: &mut Value) -> Result<Vec<u8>> {
    let frame = encode(ack);
    if frame.is_ok() || !ack["scenario"].is_string() {
        return frame;
    }
    let name = ack["scenario"].take();
    let compact = encode(ack);
    ack["scenario"] = name;
    compact
}

fn connect(dir: &Path, target: &str, command: &Value) -> Result<BufReader<UnixStream>> {
    ensure!(valid(target), "expected one explicit Studio window target");
    ensure!(
        command["op"].is_string(),
        "expected a Studio command with an op"
    );
    let mut socket = endpoint(dir, target, UnixStream::connect)
        .with_context(|| format!("cannot attach to Studio window {target}"))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.write_all(&encode(command)?)?;
    Ok(BufReader::new(socket))
}

fn receive(reader: &mut impl BufRead) -> Result<Value> {
    let mut line = Vec::new();
    reader.take(LIMIT as u64).read_until(b'\n', &mut line)?;
    ensure!(
        line.last() == Some(&b'\n'),
        "Studio disconnected or sent an oversized message"
    );
    Ok(serde_json::from_slice(&line)?)
}

pub fn attach(target: &str, command: Value) -> Result<Value> {
    ensure!(command["op"] != "watch", "use subscribe for watch");
    let mut reader = connect(&directory()?, target, &command)?;
    drop(command);
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_mins(5)))?;
    receive(&mut reader)
}

pub fn subscribe(target: &str) -> Result<()> {
    let mut reader = connect(&directory()?, target, &json!({"op":"watch"}))?;
    let mut output = io::stdout().lock();
    loop {
        writeln!(output, "{}", receive(&mut reader)?)?;
        output.flush()?;
    }
}

pub struct Request {
    pub command: Value,
    answer: SyncSender<Value>,
}

impl Request {
    pub fn reply(self, response: Value) {
        let _ = self.answer.try_send(response);
    }
}

#[derive(Default)]
struct Events {
    end: u64,
    history: VecDeque<Arc<Value>>,
    // Frames can turn over arbitrarily often between jobs. Retain another
    // bounded window of displaced reports with their stream positions.
    reports: VecDeque<(u64, Arc<Value>)>,
}

impl Events {
    fn push(&mut self, event: Value) {
        if self.history.len() == HISTORY
            && let Some(old) = self.history.pop_front()
            && old["op"] == "job"
        {
            if self.reports.len() == HISTORY {
                self.reports.pop_front();
            }
            self.reports.push_back((self.end - HISTORY as u64, old));
        }
        self.history.push_back(Arc::new(event));
        self.end += 1;
    }

    const fn watch(&self) -> Watch {
        Watch {
            cursor: self.end,
            pending: VecDeque::new(),
        }
    }
}

struct Watch {
    cursor: u64,
    pending: VecDeque<Arc<Value>>,
}

impl Watch {
    fn read(&mut self, events: &Events) -> Option<Arc<Value>> {
        if let Some(event) = self.pending.pop_front() {
            return Some(event);
        }
        let oldest = events.end - events.history.len() as u64;
        if self.cursor < oldest {
            // Pin one bounded batch while the gap is being written. A newer
            // frame supersedes readings, never a completed job's report.
            let latest_frame = events
                .history
                .iter()
                .rposition(|event| event["op"] != "job");
            let reports = events.reports.iter().map(|(pos, event)| (*pos, event));
            let recent = events
                .history
                .iter()
                .enumerate()
                .filter_map(|(index, event)| {
                    (event["op"] == "job" || Some(index) == latest_frame)
                        .then_some((oldest + index as u64, event))
                });
            for (position, event) in reports.chain(recent) {
                if position < self.cursor {
                    continue;
                }
                if self.cursor < position {
                    let dropped = position - self.cursor;
                    self.pending
                        .push_back(Arc::new(json!({"op":"gap","dropped":dropped})));
                }
                self.pending.push_back(Arc::clone(event));
                self.cursor = position + 1;
            }
            return self.pending.pop_front();
        }
        let event = events
            .history
            .get(usize::try_from(self.cursor - oldest).ok()?)?;
        self.cursor += 1;
        Some(Arc::clone(event))
    }
}

#[derive(Default)]
struct Shared {
    events: Mutex<Events>,
    closing: AtomicBool,
}

struct Endpoint(PathBuf);

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub struct Server {
    target: String,
    requests: Receiver<Request>,
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn bind() -> Result<Self> {
        Self::bind_in(&directory()?)
    }

    fn bind_in(dir: &Path) -> Result<Self> {
        let mut random = [0; 8];
        fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let target = format!("{:016x}", u64::from_ne_bytes(random));
        let path = dir.join(&target);
        let listener = endpoint(dir, &target, UnixListener::bind)?;
        let endpoint = Endpoint(path);
        listener.set_nonblocking(true)?;
        let (tx, requests) = mpsc::sync_channel(16);
        let shared = Arc::new(Shared::default());
        let state = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("studio-ipc".into())
            .spawn(move || {
                serve(listener, endpoint, &tx, &state);
            })?;
        Ok(Self {
            target,
            requests,
            shared,
            worker: Some(worker),
        })
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    /// Once queued, a command can still be applied if its caller disconnects.
    pub fn next(&self) -> Option<Request> {
        self.requests.try_recv().ok()
    }

    pub fn publish(&self, event: Value) {
        self.shared.events.lock().unwrap().push(event);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

enum State {
    Reading(Vec<u8>),
    Waiting(Receiver<Value>),
    Watching(Watch),
    Finished,
}

struct Peer {
    socket: UnixStream,
    state: State,
    pending: Vec<u8>,
    offset: usize,
    since: Instant,
}

impl Peer {
    fn new(socket: UnixStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            state: State::Reading(Vec::new()),
            pending: Vec::new(),
            offset: 0,
            since: Instant::now(),
        })
    }

    fn read_command(
        &mut self,
        tx: &SyncSender<Request>,
        watch: bool,
        shared: &Shared,
    ) -> Result<()> {
        let State::Reading(bytes) = &mut self.state else {
            return Ok(());
        };
        ensure!(self.since.elapsed() < TIMEOUT, "command timeout");
        let mut block = [0; 8192];
        let count = self.socket.read(&mut block)?;
        ensure!(count != 0, "disconnected");
        bytes.extend_from_slice(&block[..count]);
        ensure!(bytes.len() <= LIMIT, "oversized command");
        if !block[..count].contains(&b'\n') {
            return Ok(());
        }
        let command: Value = serde_json::from_slice(bytes)?;
        ensure!(command["op"].is_string(), "missing op");
        if command["op"] == "watch" {
            ensure!(watch, "too many subscriptions");
            self.state = State::Watching(shared.events.lock().unwrap().watch());
        } else {
            let (answer, rx) = mpsc::sync_channel(1);
            tx.try_send(Request { command, answer })
                .map_err(|_| anyhow::anyhow!("Studio busy"))?;
            self.state = State::Waiting(rx);
        }
        Ok(())
    }

    fn step(&mut self, shared: &Shared) -> Result<bool> {
        // A second command is invalid. Detect EOF even for idle subscribers.
        match self.socket.read(&mut [0]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            _ => return Ok(false),
        }
        if self.pending.is_empty() {
            self.pending = match &mut self.state {
                State::Waiting(rx) => match rx.try_recv() {
                    Ok(value) => {
                        self.state = State::Finished;
                        response(value)?
                    }
                    Err(TryRecvError::Empty) => return Ok(true),
                    Err(TryRecvError::Disconnected) => return Ok(false),
                },
                State::Watching(watch) => {
                    let event = watch.read(&shared.events.lock().unwrap());
                    let Some(event) = event else { return Ok(true) };
                    encode(&event).or_else(|_| encode(&json!({"op":"gap","dropped":1})))?
                }
                State::Finished | State::Reading(_) => return Ok(false),
            };
            self.since = Instant::now();
        }
        ensure!(self.since.elapsed() < TIMEOUT, "stalled reader");
        let sent = self.socket.write(&self.pending[self.offset..])?;
        self.since = Instant::now();
        self.offset += sent;
        if self.offset == self.pending.len() {
            self.pending.clear();
            self.offset = 0;
            return Ok(!matches!(self.state, State::Finished));
        }
        Ok(sent != 0)
    }
}

fn keep(result: Result<bool>) -> bool {
    result.unwrap_or_else(|e| {
        e.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock)
    })
}

fn serve(listener: UnixListener, endpoint: Endpoint, tx: &SyncSender<Request>, shared: &Shared) {
    let mut peers = Vec::new();
    while !shared.closing.load(Ordering::Acquire) {
        for _ in 0..CLIENTS {
            let Ok((socket, _)) = listener.accept() else {
                break;
            };
            if peers.len() < CLIENTS
                && let Ok(peer) = Peer::new(socket)
            {
                peers.push(peer);
            }
        }
        let mut watching = peers
            .iter()
            .filter(|peer| matches!(peer.state, State::Watching(_)))
            .count();
        peers.retain_mut(|peer| {
            if matches!(peer.state, State::Reading(_)) {
                let result = peer.read_command(tx, watching < WATCHERS, shared);
                watching += usize::from(matches!(peer.state, State::Watching(_)));
                return keep(result.map(|()| true));
            }
            keep(peer.step(shared))
        });
        thread::park_timeout(TICK);
    }

    drop(listener);
    drop(endpoint);
    // The UI has queued its final replies. Ignore unanswered requests and
    // watches. Give all applied commands one shared, bounded drain interval.
    let start = Instant::now();
    while !peers.is_empty() && start.elapsed() < TIMEOUT {
        peers.retain_mut(|peer| {
            matches!(peer.state, State::Waiting(_) | State::Finished)
                && keep(peer.step(shared))
                && matches!(peer.state, State::Finished)
        });
        if !peers.is_empty() {
            thread::park_timeout(TICK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn large_project_keeps_its_acknowledgement() -> Result<()> {
        let source = "x".repeat(LIMIT / 2);
        let original = json!({"draft":{"text":source},"source_text":source,
            "revision":12,"frame":4,"rendered_revision":11,"ms":1225,"result":"imported"});
        assert!(encode(&original).is_err());
        let reply = receive(&mut response(original)?.as_slice())?;
        assert_eq!(reply["revision"], 12);
        assert_eq!(reply["rendered_revision"], 11);
        assert_eq!(reply["result"], "imported");
        assert_eq!(reply["compact"], true);
        Ok(())
    }

    #[test]
    fn recording_status_keeps_scenario_and_transport() -> Result<()> {
        use super::super::{journey, transport::Clock};

        for end in [11, 25_001] {
            let mut events = vec![
                json!({"ms":0,"action":"boot"}),
                json!({"ms":1,"action":"show_greeter"}),
            ];
            events.extend((2..=end).map(|ms| json!({"ms":ms,"action":"retry"})));
            let draft = json!({"journeys":{"selected":"Retries","paths":[{
                "name":"Retries","cursor_ms":end,"end_ms":end,"events":events
            }]}});
            let mut clock = Clock::default();
            clock.sync(&draft);
            let mut status = clock.status();
            journey::describe(&draft, &mut status);
            let oversized = serde_json::to_vec(&status)?.len() >= LIMIT;
            assert_eq!(oversized, end == 25_001);
            status["draft"] = draft;
            let frame = response(status)?;
            assert!(frame.len() <= LIMIT);
            let reply = receive(&mut frame.as_slice())?;
            assert_eq!(reply["scenario"], "Retries");
            for (key, expected) in clock.status().as_object().unwrap() {
                assert_eq!(reply.get(key), Some(expected), "{key}");
            }
            if oversized {
                assert_eq!(reply["compact"], true);
                assert!(reply.get("events").is_none());
            } else {
                assert_eq!(reply["events"].as_array().unwrap().len(), 12);
            }
        }
        Ok(())
    }

    #[test]
    fn oversized_scenario_keeps_state_and_job() -> Result<()> {
        let job = json!({"op":"capture","capture":"still.png"});
        let status = json!({"scenario":"x".repeat(LIMIT),"state":"greeter",
            "job":job,"result":"saved"});
        let reply = receive(&mut response(status)?.as_slice())?;
        assert!(reply["scenario"].is_null());
        assert_eq!(reply["state"], "greeter");
        assert_eq!(reply["job"], job);
        assert_eq!(reply["result"], "saved");
        Ok(())
    }

    #[test]
    fn compact_status_keeps_job_after_watch_gap() -> Result<()> {
        for job in [
            json!({"op":"capture","busy":true}),
            json!({"op":"capture","revision":7,"capture":"still.png"}),
            json!({"op":"profile","error":"cancelled","cancelled":true}),
        ] {
            let original = json!({"manifest":"x".repeat(LIMIT),"revision":8,
                "busy":job["busy"] == true,"job":job,"result":{"revision":8}});
            let reply = receive(&mut response(original)?.as_slice())?;
            assert_eq!(reply["compact"], true);
            assert_eq!(reply["busy"], job["busy"] == true);
            assert_eq!(reply["job"], job);
            assert_eq!(reply["result"]["revision"], 8);
        }
        Ok(())
    }

    #[test]
    fn oversized_job_keeps_terminal_summary() -> Result<()> {
        let header = json!({"op":"sweep","revision":7,"frame":4,"ms":10,
            "layout":{"width":640,"height":360,"heads":1,"hz":60}});
        let mut job = header.clone();
        job["points"] = json!(["x".repeat(LIMIT)]);
        let reply = receive(
            &mut response(json!({"busy":false,"job":job,
            "revision":8,"result":"saved"}))?
            .as_slice(),
        )?;
        assert_eq!(reply["job"]["compact"], true);
        for (key, value) in header.as_object().unwrap() {
            assert_eq!(reply["job"][key], *value);
        }
        assert!(reply["job"]["error"].is_null());
        assert_eq!(reply["result"], "saved");
        Ok(())
    }

    #[test]
    fn oversized_command_result_keeps_small_job_intact() -> Result<()> {
        let job = json!({"op":"capture","capture":"still.png"});
        let original = json!({"busy":false,"job":job,"result":"x".repeat(LIMIT)});
        let reply = receive(&mut response(original)?.as_slice())?;
        assert_eq!(reply["job"], job);
        assert!(reply["error"].is_string());
        assert!(reply["result"].is_null());
        Ok(())
    }

    #[test]
    fn oversized_job_error_still_signals_failure() -> Result<()> {
        let reply = receive(
            &mut response(json!({"busy":false,"job":{"op":"export",
            "cancelled":true,"error":"x".repeat(LIMIT)},"result":"x".repeat(LIMIT)}))?
            .as_slice(),
        )?;
        assert_eq!(reply["job"]["op"], "export");
        assert_eq!(reply["job"]["cancelled"], true);
        assert!(
            reply["job"]["error"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(reply["error"].is_string());
        assert!(reply["result"].is_null());
        Ok(())
    }

    #[test]
    fn windows_route_independently() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let dir = private_directory(root.path())?;
        let first = Server::bind_in(&dir)?;
        let second = Server::bind_in(&dir)?;
        assert_ne!(first.target(), second.target());
        let windows = targets(&dir)?;
        for window in [&first, &second] {
            assert!(
                windows["targets"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(window.target()))
            );
        }
        let target = second.target().to_owned();
        let _partial = endpoint(&dir, &target, UnixStream::connect)?;
        let mut cli = connect(&dir, &target, &json!({"op":"seek","time":3}))?;
        cli.get_ref()
            .set_read_timeout(Some(Duration::from_secs(2)))?;
        let start = Instant::now();
        loop {
            assert!(first.next().is_none());
            if let Some(req) = second.next() {
                assert_eq!(req.command["time"], 3);
                req.reply(json!({"revision":7}));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(TICK);
        }
        assert_eq!(receive(&mut cli)?, json!({"revision":7}));
        drop(second);
        assert!(connect(&dir, &target, &json!({"op":"read"})).is_err());
        let _listener = endpoint(root.path(), "bad", UnixListener::bind)?;
        assert!(connect(&dir, "../bad", &json!({"op":"read"})).is_err());
        assert!(!dir.join(target).exists());
        Ok(())
    }

    #[test]
    fn shutdown_flushes_large_applied_reply() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = Server::bind_in(dir.path())?;
        let mut cli = connect(dir.path(), server.target(), &json!({"op":"save"}))?;
        cli.get_ref()
            .set_read_timeout(Some(Duration::from_secs(3)))?;
        let request = server.requests.recv_timeout(Duration::from_secs(2))?;
        let reply = json!({"revision":7,"frame":42,"result":"x".repeat(LIMIT/2)});
        request.reply(reply.clone());
        let path = dir.path().join(server.target());
        let worker = thread::spawn(move || drop(server));
        let start = Instant::now();
        while path.exists() {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(TICK);
        }
        let received = receive(&mut cli);
        worker.join().unwrap();
        assert_eq!(received?, reply);
        Ok(())
    }

    #[test]
    fn draining_watch_survives_partial_writes_but_stalls_expire() -> Result<()> {
        use nix::sys::socket::{setsockopt, sockopt::SndBuf};
        let (socket, mut client) = UnixStream::pair()?;
        setsockopt(&socket, SndBuf, &8192)?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut peer = Peer::new(socket)?;
        let shared = Shared::default();
        peer.state = State::Watching(shared.events.lock().unwrap().watch());
        let report = json!({"op":"job","job":{"revision":7,"data":"x".repeat(LIMIT/2)}});
        shared.events.lock().unwrap().push(report.clone());
        assert!(peer.step(&shared)?);
        assert!(peer.offset > 0);
        for frame in 0..=HISTORY {
            shared.events.lock().unwrap().push(json!({"frame":frame}));
        }
        let mut bytes = vec![0; peer.offset];
        client.read_exact(&mut bytes)?;
        peer.since -= TIMEOUT / 2;
        let progress = Instant::now();
        assert!(peer.step(&shared)?);
        assert!(peer.since >= progress);
        while !peer.pending.is_empty() {
            let start = bytes.len();
            bytes.resize(peer.offset, 0);
            client.read_exact(&mut bytes[start..])?;
            assert!(peer.step(&shared)?);
        }
        let start = bytes.len();
        bytes.resize(encode(&report)?.len(), 0);
        client.read_exact(&mut bytes[start..])?;
        assert_eq!(receive(&mut bytes.as_slice())?, report);
        let mut stream = BufReader::new(client);
        for expected in [
            json!({"op":"gap","dropped":HISTORY}),
            json!({"frame":HISTORY}),
        ] {
            assert!(peer.step(&shared)?);
            assert_eq!(receive(&mut stream)?, expected);
        }
        shared.events.lock().unwrap().push(report);
        assert!(peer.step(&shared)?);
        peer.since -= TIMEOUT;
        assert!(!keep(peer.step(&shared)));
        Ok(())
    }

    #[test]
    fn frames_cannot_evict_completed_job_before_next_busy_update() {
        let mut events = Events::default();
        let mut watch = events.watch();
        let report = json!({"op":"job","revision":7,"job":{"revision":7,"comparison":42}});
        events.push(report.clone());
        for frame in 0..HISTORY {
            events.push(json!({"op":"frame","frame":frame}));
        }
        let busy = json!({"op":"frame","revision":8,"busy":true});
        events.push(busy.clone());
        for expected in [report, json!({"op":"gap","dropped":HISTORY}), busy] {
            assert_eq!(*watch.read(&events).unwrap(), expected);
        }
        assert!(watch.read(&events).is_none());
    }

    #[test]
    fn watch_skips_to_latest_with_gap_and_detects_disconnect() -> Result<()> {
        let (socket, mut client) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut peer = Peer::new(socket)?;
        let (tx, rx) = mpsc::sync_channel(1);
        let shared = Shared::default();
        client.write_all(&encode(&json!({"op":"watch"}))?)?;
        peer.read_command(&tx, true, &shared)?;
        assert!(rx.try_recv().is_err());
        for frame in 0..=HISTORY {
            shared.events.lock().unwrap().push(json!({"frame":frame}));
        }
        let mut stream = BufReader::new(client);
        assert!(peer.step(&shared)?);
        assert_eq!(receive(&mut stream)?, json!({"op":"gap","dropped":HISTORY}));
        assert!(peer.step(&shared)?);
        assert_eq!(receive(&mut stream)?, json!({"frame":HISTORY}));
        drop(stream);
        assert!(!peer.step(&shared)?);
        Ok(())
    }

    #[test]
    fn slow_watch_keeps_profile_result_before_next_busy_frame() {
        let mut events = Events::default();
        events.push(json!({"op":"frame","frame":0}));
        let mut watch = events.watch();
        for frame in 1..HISTORY {
            events.push(json!({"op":"frame","frame":frame,"revision":7}));
        }
        let report = json!({"op":"job","revision":8,"job":{"revision":7,"points":[42]}});
        let busy = json!({"op":"frame","frame":HISTORY,"revision":8,"busy":true});
        events.push(report.clone());
        events.push(busy.clone());

        for expected in [json!({"op":"gap","dropped":HISTORY-1}), report, busy] {
            assert_eq!(*watch.read(&events).unwrap(), expected);
        }
        assert!(watch.read(&events).is_none());
    }

    #[test]
    fn overflow_keeps_reports_in_order_even_if_history_turns_over_during_gap() {
        let mut events = Events::default();
        let mut watch = events.watch();
        // Exhaust even the displaced-report buffer so exactly one job is lost.
        for revision in 1..=HISTORY + 1 {
            events.push(json!({"op":"job","job":{"revision":revision}}));
        }
        let first = json!({"op":"job","job":{"revision":HISTORY+2,"error":"cancelled"}});
        events.push(first.clone());
        for frame in 0..HISTORY - 2 {
            events.push(json!({"op":"frame","frame":frame}));
        }
        let last = json!({"op":"job","job":{"revision":HISTORY+3}});
        events.push(last.clone());
        assert_eq!(
            *watch.read(&events).unwrap(),
            json!({"op":"gap","dropped":1})
        );

        for frame in 0..HISTORY {
            events.push(json!({"op":"frame","frame":frame}));
        }
        for revision in 2..=HISTORY + 1 {
            assert_eq!(
                *watch.read(&events).unwrap(),
                json!({"op":"job","job":{"revision":revision}})
            );
        }
        for expected in [
            first,
            json!({"op":"gap","dropped":HISTORY-3}),
            json!({"op":"frame","frame":HISTORY-3}),
            last,
            json!({"op":"frame","frame":0}),
        ] {
            assert_eq!(*watch.read(&events).unwrap(), expected);
        }
    }

    #[test]
    fn full_queue_rejects_without_replacing_accepted_command() -> Result<()> {
        let shared = Shared::default();
        let (tx, rx) = mpsc::sync_channel(1);
        for revision in 0..2 {
            let (socket, mut client) = UnixStream::pair()?;
            let mut peer = Peer::new(socket)?;
            client.write_all(&encode(&json!({"op":"edit","revision":revision}))?)?;
            assert_eq!(peer.read_command(&tx, true, &shared).is_ok(), revision == 0);
        }
        assert_eq!(rx.try_recv()?.command["revision"], 0);
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn rejects_public_runtime_and_unframed_input() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755))?;
        assert!(private_directory(root.path()).is_err());
        assert!(receive(&mut &b"{}"[..]).is_err());
        assert!(encode(&json!("x".repeat(LIMIT))).is_err());
        Ok(())
    }
}
