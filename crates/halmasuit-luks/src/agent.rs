//! systemd password-agent protocol.
//!
//! Reference: <https://systemd.io/PASSWORD_AGENTS/>
//!
//! systemd-cryptsetup (and other agents that need passwords from a
//! user) writes a request file at `/run/systemd/ask-password/ask.<RANDOM>`
//! with an INI-like body:
//!
//! ```text
//! [Ask]
//! PID=1234
//! Socket=/run/systemd/ask-password/sck.<RANDOM>
//! AcceptCached=0
//! Echo=0
//! NotAfter=0
//! Message=Please enter passphrase for disk root:
//! ```
//!
//! The password agent responds by sending a Unix datagram to the
//! `Socket=` path containing:
//!
//! - `+<passphrase>` for a single-password success response, OR
//! - `+<passphrase>\0<passphrase>\0...` for multiple (rare; LUKS is single)
//! - `-` for cancel
//!
//! No trailing newline.
//!
//! The kernel guarantees `SOCK_DGRAM` `sendto` is atomic; one syscall
//! delivers one message.

use std::fs::{self, File};
use std::io::{self, Read};
use std::num::NonZeroU32;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeroize::Zeroizing;

/// A parsed ask-password request file.
///
/// The prompt always masks input and does not render the message.
#[derive(Debug, Eq, PartialEq)]
struct AskFile {
    response_socket: PathBuf,
    message: String,
    echo: bool,
    silent: bool,
    pid: Option<NonZeroU32>,
    not_after: u64,
    id: Option<String>,
}

impl AskFile {
    /// Parse the INI body of an ask-password request.
    ///
    /// The format is a single `[Ask]` section with `Key=Value` pairs.
    /// Unknown keys are ignored (forward-compatibility with future
    /// systemd extensions).
    fn parse(body: &str) -> io::Result<Self> {
        let mut socket: Option<PathBuf> = None;
        let mut message = String::new();
        let mut echo = false;
        let mut silent = false;
        let mut pid = None;
        let mut not_after = 0;
        let mut id = None;
        for line in body.lines() {
            let line = line.trim();
            // Tolerate leading section header and blank lines.
            if line.is_empty() || line.starts_with('[') || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "PID" => pid = Some(value.parse().map_err(|_| io::ErrorKind::InvalidData)?),
                "NotAfter" => not_after = value.parse().map_err(|_| io::ErrorKind::InvalidData)?,
                "Id" if id.is_some() => return Err(io::ErrorKind::InvalidData.into()),
                "Id" => id = Some(value.to_owned()),
                "Socket" => socket = Some(PathBuf::from(value)),
                "Message" => value.clone_into(&mut message),
                "Echo" => echo = matches!(value, "1" | "yes" | "true"),
                "Silent" => {
                    silent = matches!(
                        value.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    );
                }
                _ => {}
            }
        }
        let response_socket = socket.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "ask-password file missing required `Socket=` field",
            )
        })?;
        Ok(Self {
            response_socket,
            message,
            echo,
            silent,
            pid,
            not_after,
            id,
        })
    }

    fn is_live(&self) -> io::Result<bool> {
        if self
            .pid
            .is_some_and(|pid| !Path::new("/proc").join(pid.to_string()).is_dir())
        {
            return Ok(false);
        }
        Ok(self.not_after == 0 || monotonic_now()? < Duration::from_micros(self.not_after))
    }
}

// systemd uses absolute CLOCK_MONOTONIC microseconds. Instant has no
// exposed epoch and /proc/uptime includes time spent suspended.
fn monotonic_now() -> io::Result<Duration> {
    use nix::time::{ClockId, clock_gettime};
    Ok(clock_gettime(ClockId::CLOCK_MONOTONIC)?.into())
}

/// Keep the datagram connected to the endpoint chosen at prompt time.
pub struct Request {
    pub path: PathBuf,
    ask: AskFile,
    uid: u32,
    file_inode: u64,
    socket_inode: u64,
    socket: UnixDatagram,
}

impl Request {
    /// Only root-owned system requests are eligible. Disappearing,
    /// expired or malformed entries must not hold up other prompts.
    fn open(path: &Path) -> Option<Self> {
        Self::open_owned(path, 0)
            .inspect_err(|e| {
                if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) {
                    tracing::warn!(request = %path.display(), error = %e, "skipping ask-password request");
                }
            })
            .ok()
    }

    fn open_owned(path: &Path, uid: u32) -> io::Result<Self> {
        use nix::fcntl::OFlag;
        let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = fs::symlink_metadata(dir)?;
        if !parent.is_dir() || parent.uid() != uid || parent.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut file = File::options()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut body = String::new();
        file.read_to_string(&mut body)?;
        let ask = AskFile::parse(&body)?;
        if !ask.is_live()? {
            return Err(io::ErrorKind::NotFound.into());
        }
        if !ask.response_socket.is_absolute() || ask.response_socket.parent() != Some(dir) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let endpoint = fs::symlink_metadata(&ask.response_socket)?;
        if !endpoint.file_type().is_socket() || endpoint.uid() != uid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        socket.connect(&ask.response_socket)?;
        Ok(Self {
            path: path.to_owned(),
            ask,
            uid,
            file_inode: meta.ino(),
            socket_inode: endpoint.ino(),
            socket,
        })
    }

    /// Revalidate on each poll and immediately before replying. Never
    /// carry typed input over to a replacement request at the same path.
    pub fn is_current(&self) -> bool {
        Self::open_owned(&self.path, self.uid).is_ok_and(|other| {
            self.file_inode == other.file_inode
                && self.socket_inode == other.socket_inode
                && self.ask == other.ask
        })
    }

    fn volume(&self) -> Option<&str> {
        self.ask
            .id
            .as_deref()
            .and_then(|id| id.strip_prefix("cryptsetup:"))
            .filter(|volume| !volume.is_empty())
    }

    /// Match the request identifier literally. Device aliases do not
    /// implicitly authorize each other.
    pub fn accepts_keyfile(&self, volumes: &[String]) -> bool {
        self.volume()
            .is_some_and(|id| volumes.iter().any(|v| v == id))
    }

    pub fn question(&self) -> crate::prompt::Question<'_> {
        crate::prompt::Question {
            volume: self.volume(),
            silent: self.ask.silent,
        }
    }

    /// The wire copy is wiped on both success and error. The caller
    /// owns the input buffer and wipes it separately.
    pub fn send_passphrase(&self, passphrase: &[u8]) -> io::Result<()> {
        let mut frame = Zeroizing::new(Vec::with_capacity(passphrase.len() + 1));
        frame.push(b'+');
        frame.extend_from_slice(passphrase);
        self.send(&frame)
    }

    /// Read the key directly into the guarded frame. Even a partial
    /// read followed by an error leaves no unguarded copy.
    pub fn send_keyfile(&self, key: &File, volumes: &[String]) -> io::Result<()> {
        if !self.accepts_keyfile(volumes) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let len = usize::try_from(key.metadata()?.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        let frame_len = len.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
        let mut frame = Zeroizing::new(vec![0; frame_len]);
        frame[0] = b'+';
        key.read_exact_at(&mut frame[1..], 0)?;
        self.send(&frame)
    }

    pub fn send_cancel(&self) -> io::Result<()> {
        self.send(b"-")
    }

    fn send(&self, frame: &[u8]) -> io::Result<()> {
        if !self.is_current() {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.socket.send(frame)?;
        Ok(())
    }
}

pub fn live_requests(ask_dir: &Path) -> impl Iterator<Item = Request> {
    let paths = outstanding_requests(ask_dir).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan ask-password dir");
        Vec::new()
    });
    paths.into_iter().filter_map(|path| Request::open(&path))
}

/// Scan `/run/systemd/ask-password/` for outstanding `ask.*` request
/// files. Returns them in directory-iteration order (typically the
/// kernel's underlying file-creation order on a tmpfs). systemd
/// guarantees the dir exists when the agent system is in use; we
/// tolerate ENOENT as "no requests pending" since the dir may not
/// exist before the first request lands.
///
/// The per-call `Vec<PathBuf>` allocation is intentional: this runs
/// at 5Hz on a typically-empty directory; the empty `Vec::new()` does
/// not allocate at all (Rust's `Vec` is zero-alloc until first push),
/// and the rare populated case allocates a single entry. Returning an
/// iterator would let callers compose without the Vec, but the
/// callers currently iterate-then-drop, so the alloc is a wash; the
/// `Vec` return shape keeps the API straightforward. Profile-confirm
/// before optimising further.
fn outstanding_requests(ask_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let read_dir = match std::fs::read_dir(ask_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in read_dir {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("ask.") {
            out.push(entry.path());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn parse_valid_ask_extracts_required_fields() {
        let body = "[Ask]\n\
                    PID=1234\n\
                    Socket=/run/systemd/ask-password/sck.ABCDEF\n\
                    AcceptCached=0\n\
                    Echo=0\n\
                    NotAfter=0\n\
                    Message=Please enter passphrase for disk root:\n";
        let parsed = AskFile::parse(body).expect("parse should succeed");
        assert_eq!(
            parsed.response_socket,
            PathBuf::from("/run/systemd/ask-password/sck.ABCDEF")
        );
        assert_eq!(parsed.message, "Please enter passphrase for disk root:");
        assert!(!parsed.echo);
        assert_eq!(parsed.pid, NonZeroU32::new(1234));
        assert_eq!(parsed.not_after, 0);
        assert!(AskFile::parse("[Ask]\nSocket=/x\nPID=0").is_err());
        assert!(AskFile::parse("[Ask]\nSocket=/x\nNotAfter=invalid").is_err());
    }

    #[test]
    fn parse_echo_true_variants_set_echo_flag() {
        for echo_value in ["1", "yes", "true"] {
            let body = format!("[Ask]\nSocket=/x\nEcho={echo_value}\n");
            let parsed = AskFile::parse(&body).expect("parse");
            assert!(parsed.echo, "Echo={echo_value} must set echo=true");
        }
    }

    #[test]
    fn parse_missing_socket_field_is_an_error() {
        let body = "[Ask]\nMessage=no socket\n";
        let err = AskFile::parse(body).expect_err("parse must reject");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn parse_tolerates_unknown_keys_for_forward_compat() {
        let body = "[Ask]\nSocket=/x\nFutureSystemdKey=ignored\n";
        let parsed = AskFile::parse(body).expect("parse must accept unknown keys");
        assert_eq!(parsed.response_socket, PathBuf::from("/x"));
    }

    #[test]
    fn parse_handles_comments_and_blank_lines() {
        let body = "\n# a comment\n[Ask]\n\nSocket=/x\nMessage=hi\n";
        let parsed = AskFile::parse(body).expect("parse must accept comments");
        assert_eq!(parsed.message, "hi");
    }

    #[test]
    fn outstanding_requests_returns_only_ask_prefixed_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // ask.* matches, sck.* does not, neither does a stray .txt.
        std::fs::write(tmp.path().join("ask.AAA"), "").expect("write ask file");
        std::fs::write(tmp.path().join("ask.BBB"), "").expect("write ask file");
        std::fs::write(tmp.path().join("sck.CCC"), "").expect("write sck file");
        std::fs::write(tmp.path().join("stray.txt"), "").expect("write stray");
        let mut found = outstanding_requests(tmp.path()).expect("scan");
        found.sort();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].file_name().unwrap(), "ask.AAA");
        assert_eq!(found[1].file_name().unwrap(), "ask.BBB");
    }

    #[test]
    fn outstanding_requests_returns_empty_when_dir_missing() {
        let path = std::path::Path::new("/this/dir/does/not/exist/ever");
        let found = outstanding_requests(path).expect("missing dir must be Ok(empty)");
        assert_eq!(found, [] as [std::path::PathBuf; 0]);
    }

    fn request_in(dir: &Path) -> (Request, UnixDatagram) {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("set directory mode");
        let socket = dir.join("sck.TEST");
        let listener = UnixDatagram::bind(&socket).expect("bind response socket");
        let path = dir.join("ask.TEST");
        let body = format!(
            "[Ask]\nSocket={}\nMessage=Test\nPID={}\n",
            socket.display(),
            std::process::id()
        );
        fs::write(&path, body).expect("write ask file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("set request mode");
        let uid = fs::metadata(dir).expect("metadata").uid();
        let request = Request::open_owned(&path, uid).expect("read+parse");
        (request, listener)
    }

    #[test]
    fn changing_silent_changes_the_request() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (ask, _listener) = request_in(tmp.path());
        let body = fs::read_to_string(&ask.path).expect("read request");
        for value in ["1", "true", "yes", "ON"] {
            fs::write(&ask.path, format!("{body}Silent={value}\n")).expect("update request");
            assert!(
                !ask.is_current(),
                "new input visibility must reset the prompt"
            );
            let updated = Request::open_owned(&ask.path, ask.uid).expect("read update");
            assert!(updated.question().silent);
        }
    }

    #[test]
    fn send_passphrase_writes_plus_prefix_and_passphrase() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (ask, listener) = request_in(tmp.path());
        ask.send_passphrase(b"hunter2").expect("send_passphrase");

        let mut buf = [0u8; 64];
        let (n, _) = listener.recv_from(&mut buf).expect("recv");
        assert_eq!(&buf[..n], b"+hunter2");

        let key = tempfile::tempfile().expect("key file");
        key.write_all_at(b"hunter2", 0).expect("write key");
        let volumes = [String::from("/dev/vdb")];
        assert!(ask.send_keyfile(&key, &volumes).is_err());
        let body = fs::read_to_string(&ask.path).expect("read request");
        fs::write(&ask.path, format!("{body}Id=cryptsetup:/dev/vdb\n")).expect("identify request");
        let identified = Request::open_owned(&ask.path, ask.uid).expect("load updated request");
        for denied in [vec![], vec!["/dev/vdb1".into()], vec!["/dev/vd".into()]] {
            let err = identified
                .send_keyfile(&key, &denied)
                .expect_err("unlisted volume");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
        identified
            .send_keyfile(&key, &volumes)
            .expect("send_keyfile");
        let (n, _) = listener.recv_from(&mut buf).expect("recv keyfile response");
        assert_eq!(&buf[..n], b"+hunter2");
        let ambiguous = format!("{body}Id=cryptsetup:/dev/vdb\nId=cryptsetup:/dev/vdc\n");
        assert!(AskFile::parse(&ambiguous).is_err());
    }

    #[test]
    fn send_cancel_writes_minus_byte() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (ask, listener) = request_in(tmp.path());
        ask.send_cancel().expect("send_cancel");

        let mut buf = [0u8; 4];
        let (n, _) = listener.recv_from(&mut buf).expect("recv");
        assert_eq!(&buf[..n], b"-");
    }

    #[test]
    fn read_from_disk_round_trips_through_parse() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (parsed, _listener) = request_in(tmp.path());
        assert_eq!(parsed.ask.message, "Test");
        let volumes = [String::from("/dev/vda"), String::from("/dev/vdb")];
        assert!(!parsed.accepts_keyfile(&volumes));
        let mut identified = Request::open_owned(&parsed.path, parsed.uid).expect("request");
        identified.ask.id = Some("cryptsetup:/dev/vdb".into());
        assert!(identified.accepts_keyfile(&volumes));
        identified.ask.id = Some("other".into());
        assert!(!identified.accepts_keyfile(&volumes));
        assert!(Request::open_owned(&parsed.path, parsed.uid.wrapping_add(1)).is_err());

        let body = fs::read_to_string(&parsed.path).expect("read request");
        fs::write(&parsed.path, format!("{body}NotAfter=1\n")).expect("expire request");
        assert!(!parsed.is_current());
        assert!(parsed.send_cancel().is_err());
    }
}
