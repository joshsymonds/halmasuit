//! DRM selection and descriptor handoff for bootstrap and unmanaged launches.
//! Keep graphics initialization in the renderer, after the credential drop.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use smithay::reexports::drm::{self, control};
use thiserror::Error;

use crate::{render_node, seat_fds};

const CARD_PATH: &str = "HALMASUIT_DRM_CARD_PATH";
const CARD_FD: &str = "HALMASUIT_DRM_CARD_FD";
const RENDER_PATH: &str = "HALMASUIT_DRM_RENDER_PATH";
const RENDER_FD: &str = "HALMASUIT_DRM_RENDER_FD";

/// An open DRM node. The resolved path is for diagnostics only after exec.
#[derive(Debug)]
pub struct Node {
    pub path: PathBuf,
    pub fd: OwnedFd,
}

/// The scanout card and, for split rendering, a separate render node.
#[derive(Debug)]
pub struct Devices {
    pub card: Node,
    pub render: Option<Node>,
}

/// Open the configured devices before dropping credentials.
///
/// The caller makes the returned descriptors inheritable and keeps them
/// alive through exec. Bootstrap always requires a scanout card.
pub fn prepare(cmd: &mut Command) -> io::Result<Vec<OwnedFd>> {
    if std::env::var_os("HALMASUIT_SKIP_DRM_MASTER").is_some() {
        return Err(io::Error::other(
            "HALMASUIT_SKIP_DRM_MASTER is the dev/test bypass; refusing to honor it in bootstrap",
        ));
    }
    Ok(open_devices()?.pass_to(cmd))
}

impl Devices {
    fn pass_to(self, cmd: &mut Command) -> Vec<OwnedFd> {
        cmd.env(CARD_PATH, self.card.path)
            .env(CARD_FD, self.card.fd.as_raw_fd().to_string());
        let mut fds = vec![self.card.fd];
        if let Some(render) = self.render {
            cmd.env(RENDER_PATH, render.path)
                .env(RENDER_FD, render.fd.as_raw_fd().to_string());
            fds.push(render.fd);
        } else {
            // An ambient value must never turn single-device rendering
            // into a request to take ownership of some other descriptor.
            cmd.env_remove(RENDER_PATH).env_remove(RENDER_FD);
        }
        fds
    }

    fn inherited() -> io::Result<Self> {
        let card = inherited_node(CARD_PATH, CARD_FD, is_dev_dri_card_path)?
            .ok_or_else(|| io::Error::other("bootstrap did not pass a DRM card"))?;
        let render = inherited_node(RENDER_PATH, RENDER_FD, render_node::is_render_node_path)?;
        Ok(Self { card, render })
    }
}

fn inherited_node(
    path_key: &str,
    fd_key: &str,
    valid_path: fn(&str) -> bool,
) -> io::Result<Option<Node>> {
    match (std::env::var_os(path_key), seat_fds::from_env(fd_key)?) {
        (None, None) => Ok(None),
        (Some(path), Some(fd)) if path.to_str().is_some_and(valid_path) => Ok(Some(Node {
            path: path.into(),
            fd,
        })),
        _ => Err(io::Error::other(format!(
            "invalid bootstrap pair {path_key} / {fd_key}"
        ))),
    }
}

/// Claim bootstrap's descriptors exactly once, restoring CLOEXEC before
/// initializing the renderer. Only unmanaged dev launches may open nodes
/// themselves or request a synthetic output.
pub fn for_renderer() -> io::Result<Option<Devices>> {
    match std::env::var_os("HALMASUIT_BOOTSTRAPPED") {
        Some(marker) if marker == "1" => return Devices::inherited().map(Some),
        Some(_) => return Err(io::Error::other("invalid HALMASUIT_BOOTSTRAPPED")),
        None => {}
    }

    if std::env::var_os("HALMASUIT_SKIP_DRM_MASTER").is_some() {
        if nix::unistd::geteuid().is_root() {
            return Err(io::Error::other(
                "HALMASUIT_SKIP_DRM_MASTER is the dev/test bypass; refusing \
                 to honor it under euid 0",
            ));
        }
        // A malformed render spec still fails startup on the bypass.
        render_node_spec_from_env()?;
        tracing::warn!(
            "HALMASUIT_SKIP_DRM_MASTER set — not acquiring DRM master. \
             This is the dev/test bypass; production deployments \
             MUST NOT set it."
        );
        return Ok(None);
    }
    open_devices().map(Some)
}

fn open_devices() -> io::Result<Devices> {
    let raw = std::env::var_os("HALMASUIT_DRM_DEVICE")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_default();
    let spec = DrmDeviceSpec::from_env_value(&raw)
        .map_err(|e| io::Error::other(format!("HALMASUIT_DRM_DEVICE rejected: {e}")))?;
    tracing::info!(target: "halmasuit", ?spec, "resolving DRM device");
    let card = resolve_drm_device(&spec, DRM_RESOLVE_DEADLINE)?;
    tracing::info!(target: "halmasuit", path = ?card.path, "DRM device resolved");
    let render = if let Some(spec) = render_node_spec_from_env()? {
        let render_node_path = render_node::resolve(&spec, DRM_RESOLVE_DEADLINE)?;
        tracing::info!(target: "halmasuit", ?render_node_path, "render node resolved");
        Some(Node::open(render_node_path)?)
    } else {
        None
    };
    Ok(Devices { card, render })
}

impl Node {
    fn open(path: PathBuf) -> io::Result<Self> {
        // OpenOptions sets CLOEXEC. Reject symlinks at the open itself,
        // including when discovery used sysfs or enumerated the directory.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", path.display())))?;
        Ok(Self {
            path,
            fd: file.into(),
        })
    }
}

// ─── DRM device selection ────────────────────────────────────────────
//
// Halmasuit historically opened `/dev/dri/card0` directly, which works
// on single-DRM-device hosts (every test VM) but fails on real hardware
// where the kernel may register multiple DRM devices in non-deterministic
// order (e.g., gnomon: simpledrm + chipset-side DRM + NVIDIA — card0 ends
// up being the wrong device). `DrmDeviceSpec` + `resolve_drm_device`
// replace that hardcode with a three-mode selector:
//
//   * `Auto`  — iterate `/dev/dri/card*`, pick the first with at least
//                one `Connection::Connected` connector (libdrm probe).
//   * `Path`  — open the supplied path as-is.
//   * `Pci`   — match by PCI BDF via `/sys/class/drm/cardN/device`.
//
// All three modes wrap a deadline-bounded retry: udev may not have
// finished creating the device node when halmasuit's initramfs unit
// fires (`systemd-modules-load` deactivates BEFORE udev drains its event
// queue), so the resolver polls every 100ms up to `deadline`, retrying
// on `ErrorKind::NotFound` and propagating any other error immediately.

/// How the caller specifies which DRM device halmasuit should open.
///
/// Parsed from the `HALMASUIT_DRM_DEVICE` env var:
///   * empty / unset → [`DrmDeviceSpec::Auto`]
///   * starts with `pci:` → [`DrmDeviceSpec::Pci`] with the parsed BDF
///   * anything else → [`DrmDeviceSpec::Path`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrmDeviceSpec {
    /// Iterate `/dev/dri/card*` and pick the first card with at least
    /// one connector reporting `Connection::Connected`.
    Auto,
    /// Use the exact path as-is. The caller knows which `cardN` it
    /// wants (e.g., explicit gnomon-side override during early bringup
    /// before the operator has measured the PCI BDF).
    Path(PathBuf),
    /// Look up the matching `/dev/dri/cardN` by reading
    /// `/sys/class/drm/cardN/device` and comparing against the BDF.
    /// Stable across reboots regardless of kernel probe order.
    Pci(PciBdf),
}

/// A validated PCI BDF in `DDDD:BB:DD.F` format (domain `[0-9a-f]{4}`,
/// bus `[0-9a-f]{2}`, device `[0-9a-f]{2}`, function `[0-7]`).
///
/// Stored normalized to lowercase so the comparison against
/// `/sys/class/drm/cardN/device` symlinks (which Linux emits in
/// lowercase) is a simple string match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciBdf(String);

/// Parser-rejection reasons for [`PciBdf::parse`].
///
/// The raw input is deliberately NOT included in the `Display` impl.
/// `HALMASUIT_DRM_DEVICE` is set from a trusted source (the NixOS unit
/// `environment =` block) today, but if the source ever changes (e.g.,
/// consumed from a less-trusted env pass-through), echoing the raw
/// input into journald would leak attacker-controlled bytes into logs.
/// Callers wanting the raw value back must capture it themselves
/// before calling `parse`.
#[derive(Debug, Error)]
pub enum BdfParseError {
    /// The string doesn't match the `DDDD:BB:DD.F` shape.
    #[error("PCI BDF must be 'DDDD:BB:DD.F'")]
    BadFormat,
    /// The function digit is outside `0..=7`.
    #[error("PCI BDF function digit must be 0-7")]
    BadFunction,
}

impl PciBdf {
    /// Parse a `DDDD:BB:DD.F` string. Accepts both hex cases; stores
    /// normalized to lowercase.
    ///
    /// # Errors
    ///
    /// Returns [`BdfParseError::BadFormat`] if the structural shape is
    /// wrong (missing separators, wrong digit count, non-hex digits).
    /// Returns [`BdfParseError::BadFunction`] if the function digit is
    /// `>= 8` (PCI functions are 3 bits).
    pub fn parse(s: &str) -> Result<Self, BdfParseError> {
        // Shape: 4 hex : 2 hex : 2 hex . 1 hex
        let (domain_bus_dev, function) = s.rsplit_once('.').ok_or(BdfParseError::BadFormat)?;
        if function.len() != 1 {
            return Err(BdfParseError::BadFormat);
        }
        let function_digit =
            u8::from_str_radix(function, 16).map_err(|_| BdfParseError::BadFormat)?;
        if function_digit > 7 {
            return Err(BdfParseError::BadFunction);
        }

        let parts: Vec<&str> = domain_bus_dev.split(':').collect();
        if parts.len() != 3 {
            return Err(BdfParseError::BadFormat);
        }
        let [domain, bus, device] = [parts[0], parts[1], parts[2]];
        if domain.len() != 4 || bus.len() != 2 || device.len() != 2 {
            return Err(BdfParseError::BadFormat);
        }
        // Validate each segment is pure hex.
        u32::from_str_radix(domain, 16).map_err(|_| BdfParseError::BadFormat)?;
        u8::from_str_radix(bus, 16).map_err(|_| BdfParseError::BadFormat)?;
        u8::from_str_radix(device, 16).map_err(|_| BdfParseError::BadFormat)?;

        Ok(Self(s.to_ascii_lowercase()))
    }

    /// The BDF as a lowercase string (e.g., `0000:01:00.0`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl DrmDeviceSpec {
    /// Parse a `HALMASUIT_DRM_DEVICE` env value into a spec.
    ///
    /// Empty input → [`DrmDeviceSpec::Auto`]. A `pci:`-prefixed value
    /// is parsed via [`PciBdf::parse`]. Anything else is treated as a
    /// path and must look like `/dev/dri/cardN` (a literal DRM device
    /// path) — the parser rejects other shapes with [`PathShapeError`]
    /// as defense-in-depth against environments where the env var
    /// might come from a less-trusted source than the unit's static
    /// `environment =` block.
    ///
    /// # Errors
    ///
    /// Returns [`BdfParseError`] if a `pci:`-prefixed value has an
    /// unparsable BDF, or [`PathShapeError`] (boxed via
    /// [`DrmDeviceSpecParseError`]) if a path-shaped value doesn't
    /// match `/dev/dri/card[0-9]+`.
    pub fn from_env_value(s: &str) -> Result<Self, DrmDeviceSpecParseError> {
        if s.is_empty() {
            Ok(Self::Auto)
        } else if let Some(rest) = s.strip_prefix("pci:") {
            Ok(Self::Pci(PciBdf::parse(rest)?))
        } else if is_dev_dri_card_path(s) {
            Ok(Self::Path(PathBuf::from(s)))
        } else {
            Err(DrmDeviceSpecParseError::BadPath(PathShapeError))
        }
    }
}

/// Reject anything that isn't structurally `/dev/dri/card[0-9]+`.
///
/// Implementing without regex to avoid a dep just for this; the shape
/// is fixed and trivial.
fn is_dev_dri_card_path(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("/dev/dri/card") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Errors from [`DrmDeviceSpec::from_env_value`].
///
/// The raw input string is deliberately NOT included in the message —
/// `HALMASUIT_DRM_DEVICE` is set from a trusted source today, but if
/// the source ever changes (e.g., consumed from a less-trusted env
/// pass-through), logging the raw input could surface attacker-
/// controlled bytes into journald.
#[derive(Debug, Error)]
pub enum DrmDeviceSpecParseError {
    /// The `pci:`-prefixed value failed BDF validation.
    #[error("HALMASUIT_DRM_DEVICE pci: value did not parse as a BDF")]
    BadBdf(#[from] BdfParseError),
    /// The path-shaped value wasn't `/dev/dri/card[0-9]+`.
    #[error("HALMASUIT_DRM_DEVICE path must match /dev/dri/card[0-9]+")]
    BadPath(#[from] PathShapeError),
}

/// Marker error type — see [`DrmDeviceSpecParseError::BadPath`].
#[derive(Debug, Error)]
#[error("path shape rejected")]
pub struct PathShapeError;

/// How often the retry loop polls when the device isn't there yet.
const RESOLVE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The sysfs class directory the BDF walks read.
pub(crate) const SYS_CLASS_DRM: &str = "/sys/class/drm";

/// Resolve and open the `/dev/dri/cardN` selected by [`DrmDeviceSpec`],
/// retrying on `NotFound`-class errors until either resolution
/// succeeds or `deadline` elapses (polls every
/// [`RESOLVE_POLL_INTERVAL`]).
///
/// `Auto` iterates `/dev/dri/card*`, opens each, and picks the first
/// card with at least one connector reporting `Connection::Connected`.
/// `Path` opens the supplied path once it exists. `Pci` looks up the
/// matching card via `/sys/class/drm/cardN/device`.
///
/// Non-`NotFound` errors (e.g., `EACCES` reading `/dev/dri/`) propagate
/// immediately without retry — the caller will not recover by polling.
///
/// # Errors
///
/// Returns [`io::Error`] of kind `NotFound` if the deadline elapses
/// without resolution; propagates any other I/O error from the first
/// failing call.
fn resolve_drm_device(spec: &DrmDeviceSpec, deadline: Duration) -> io::Result<Node> {
    poll_until_present(&format!("DRM device {spec:?}"), deadline, || {
        try_resolve_once(spec)
    })
}

/// Run `probe` until it yields a result or `deadline` elapses. The first
/// probe is unconditional, so an already-present node resolves with no
/// sleep. `Ok(None)` from the probe means "not yet — retry"; an `Err`
/// propagates immediately.
///
/// # Errors
///
/// Returns [`io::ErrorKind::NotFound`] naming `what` if the deadline
/// elapses; propagates any other error from `probe`.
pub(crate) fn poll_until_present<T, F>(
    what: &str,
    deadline: Duration,
    mut probe: F,
) -> io::Result<T>
where
    F: FnMut() -> io::Result<Option<T>>,
{
    let start = Instant::now();
    if let Some(p) = probe()? {
        return Ok(p);
    }
    // Subsequent probes: sleep, then check deadline BEFORE probing.
    // This keeps the probe count bounded by ceil(deadline / interval)
    // rather than doing one extra probe AFTER the deadline trips.
    loop {
        std::thread::sleep(RESOLVE_POLL_INTERVAL);
        if start.elapsed() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{what} not present within {deadline:?}"),
            ));
        }
        if let Some(p) = probe()? {
            return Ok(p);
        }
    }
}

/// Single pass at resolution. `Ok(None)` means "not yet — retry";
/// `Err(_)` propagates immediately to the caller.
fn try_resolve_once(spec: &DrmDeviceSpec) -> io::Result<Option<Node>> {
    let path = match spec {
        DrmDeviceSpec::Auto => return find_auto(),
        DrmDeviceSpec::Path(p) => probe_device_path(p)?,
        DrmDeviceSpec::Pci(bdf) => find_dri_node_by_bdf(Path::new(SYS_CLASS_DRM), "card", bdf)?,
    };
    match path.map(Node::open).transpose() {
        // A PCI entry can appear in sysfs ahead of its device node.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}

/// Probe a literal DRM node path. `symlink_metadata` (vs.
/// `Path::exists` → `metadata`) does not traverse symlinks. We're
/// addressing a literal DRM device node; a symlink in `/dev/dri/`
/// (whatever its target) is rejected. Defense-in-depth against a future
/// wiring that might let a less-trusted source set the env.
pub(crate) fn probe_device_path(p: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(p) {
        Ok(md) if md.file_type().is_symlink() => Ok(None),
        Ok(_) => Ok(Some(p.to_path_buf())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Keep the first connected card open from discovery through exec. The
/// kernel's first-opener master designation belongs to this descriptor.
fn find_auto() -> io::Result<Option<Node>> {
    // Honor the resolver contract: NotFound is "not yet — caller
    // retries"; any other error (EACCES, EIO, EMFILE…) propagates so
    // the operator sees the real failure instead of a misleading
    // deadline-exhausted NotFound at the end of the 10s wait. Matches
    // `find_dri_node_by_bdf`'s shape below.
    let read_dir = match std::fs::read_dir("/dev/dri") {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };

    let mut cards: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        // Same posture for per-entry I/O errors: propagate rather
        // than silently skip.
        let entry = entry?;
        let path = entry.path();
        if path.to_str().is_some_and(is_dev_dri_card_path) && !entry.file_type()?.is_symlink() {
            cards.push(path);
        }
    }
    cards.sort();

    // Trace the discovered card list so the multi-DRM VM test can
    // assert Auto-mode actually iterated the directory (rather than
    // a regression that hardcoded /dev/dri/card0 returning the same
    // card without probing anything).
    tracing::info!(target: "halmasuit::drm", ?cards, "DRM auto-discover: enumerated card candidates");

    for path in cards {
        let card = match Node::open(path) {
            Ok(node) => node,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(e) => return Err(e),
        };
        if card_has_connected_connector(card.fd.as_fd()) {
            return Ok(Some(card));
        }
    }
    Ok(None)
}

// Borrow the candidate for drm-rs queries. Smithay's DrmDeviceFd tries
// SET_MASTER on construction and DROP_MASTER on drop, so only construct
// it once in the renderer for the selected device.
struct CardProbe<'a>(BorrowedFd<'a>);

impl AsFd for CardProbe<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0
    }
}

impl drm::Device for CardProbe<'_> {}
impl control::Device for CardProbe<'_> {}

fn card_has_connected_connector(fd: BorrowedFd<'_>) -> bool {
    use control::{Device as _, connector};
    let card = CardProbe(fd);
    let Ok(handles) = card.resource_handles() else {
        return false;
    };
    handles.connectors().iter().any(|&handle| {
        card.get_connector(handle, false)
            .is_ok_and(|info| info.state() == connector::State::Connected)
    })
}

/// Walk `sys_class_drm` for the `<prefix>N` node (`card` or `renderD`)
/// whose `device` symlink target's basename matches `bdf`, and return its
/// `/dev/dri` path. `Ok(None)` means "no match yet" (caller retries —
/// udev may not have populated the sysfs link yet).
pub(crate) fn find_dri_node_by_bdf(
    sys_class_drm: &Path,
    prefix: &str,
    bdf: &PciBdf,
) -> io::Result<Option<PathBuf>> {
    let read_dir = match std::fs::read_dir(sys_class_drm) {
        Ok(d) => d,
        // The class directory hasn't been populated yet — caller retries.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let target_bdf = bdf.as_str();

    for entry in read_dir {
        // Propagate I/O errors reading the directory (e.g., EACCES)
        // instead of swallowing them — the caller cannot recover by
        // polling.
        let entry = entry?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Some(digits) = name.strip_prefix(prefix) else {
            continue;
        };
        if digits.parse::<u32>().is_err() {
            continue;
        }

        // The `device` symlink may legitimately be absent on partial
        // udev population — treat NotFound as "skip this node, try the
        // next" and propagate other errors.
        let device_symlink = entry.path().join("device");
        let target = match std::fs::read_link(&device_symlink) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let Some(basename_os) = target.file_name() else {
            continue;
        };
        let Some(basename) = basename_os.to_str() else {
            continue;
        };
        if basename.eq_ignore_ascii_case(target_bdf) {
            return Ok(Some(PathBuf::from(format!("/dev/dri/{name}"))));
        }
    }
    Ok(None)
}

/// Read `HALMASUIT_RENDER_NODE` (see [`render_node::RenderNodeSpec`]).
/// Unset or empty yields `None`, leaving the single-device path unchanged.
/// A non-UTF-8 value fails startup, as does any value that does not parse.
/// The error text does not echo the value.
fn render_node_spec_from_env() -> io::Result<Option<render_node::RenderNodeSpec>> {
    let raw = match std::env::var_os("HALMASUIT_RENDER_NODE") {
        None => String::new(),
        Some(v) => v
            .into_string()
            .map_err(|_| io::Error::other("HALMASUIT_RENDER_NODE is not valid UTF-8"))?,
    };
    render_node::RenderNodeSpec::from_env_value(&raw)
        .map_err(|e| io::Error::other(format!("HALMASUIT_RENDER_NODE rejected: {e}")))
}

/// How long [`resolve_drm_device`] retries on `NotFound`-class
/// errors before giving up. 10 s is comfortably above the observed
/// gnomon race (nvidia_drm module insertion → udev node creation
/// completes within a few hundred ms of `systemd-modules-load.service`
/// deactivating); short enough that a missing GPU fails the boot
/// reasonably fast.
const DRM_RESOLVE_DEADLINE: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn stand_in(path: &str) -> Node {
        Node {
            path: PathBuf::from(path),
            fd: tempfile::tempfile().unwrap().into(),
        }
    }

    #[test]
    fn opened_node_is_nonblocking_and_cloexec_until_bootstrap_handoff() {
        use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
        let file = tempfile::NamedTempFile::new().unwrap();
        let node = Node::open(file.path().to_owned()).unwrap();
        let flags = fcntl(&node.fd, FcntlArg::F_GETFL).unwrap();
        assert!(OFlag::from_bits_retain(flags).contains(OFlag::O_RDWR | OFlag::O_NONBLOCK));
        let flags = fcntl(&node.fd, FcntlArg::F_GETFD).unwrap();
        assert!(FdFlag::from_bits_retain(flags).contains(FdFlag::FD_CLOEXEC));
    }

    #[test]
    fn split_handoff_pairs_each_path_with_its_original_descriptor() {
        let card = stand_in("/dev/dri/card1");
        let render = stand_in("/dev/dri/renderD129");
        let card_fd = card.fd.as_raw_fd();
        let render_fd = render.fd.as_raw_fd();
        let mut cmd = Command::new("halmasuit");
        let fds = Devices {
            card,
            render: Some(render),
        }
        .pass_to(&mut cmd);
        assert_eq!(fds.len(), 2);
        assert_eq!(fds[0].as_raw_fd(), card_fd);
        assert_eq!(fds[1].as_raw_fd(), render_fd);
        let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            env[OsStr::new(CARD_PATH)],
            Some(OsStr::new("/dev/dri/card1"))
        );
        assert_eq!(
            env[OsStr::new(CARD_FD)],
            Some(OsStr::new(&card_fd.to_string()))
        );
        assert_eq!(
            env[OsStr::new(RENDER_PATH)],
            Some(OsStr::new("/dev/dri/renderD129"))
        );
        assert_eq!(
            env[OsStr::new(RENDER_FD)],
            Some(OsStr::new(&render_fd.to_string()))
        );
    }

    #[test]
    fn single_device_handoff_clears_ambient_render_keys() {
        let mut cmd = Command::new("halmasuit");
        cmd.env(RENDER_PATH, "/dev/dri/renderD128")
            .env(RENDER_FD, "9");
        let fds = Devices {
            card: stand_in("/dev/dri/card0"),
            render: None,
        }
        .pass_to(&mut cmd);
        assert_eq!(fds.len(), 1);
        let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(env[OsStr::new(RENDER_PATH)], None);
        assert_eq!(env[OsStr::new(RENDER_FD)], None);
    }

    // ── DRM device spec parsing + resolver tests ────────────────────
    // These tests cover [`DrmDeviceSpec::from_env_value`],
    // [`PciBdf::parse`], and the [`resolve_drm_device`] deadline
    // behavior for the Path arm. Auto and Pci runtime probing are
    // exercised by the multi-DRM VM test (DRM5).

    #[test]
    fn empty_env_parses_to_auto() {
        assert_eq!(
            DrmDeviceSpec::from_env_value("").unwrap(),
            DrmDeviceSpec::Auto
        );
    }

    #[test]
    fn path_env_parses_to_path() {
        match DrmDeviceSpec::from_env_value("/dev/dri/card1").unwrap() {
            DrmDeviceSpec::Path(p) => assert_eq!(p, PathBuf::from("/dev/dri/card1")),
            other => panic!("expected Path, got {other:?}"),
        }
    }

    #[test]
    fn pci_env_parses_to_pci_with_valid_bdf() {
        match DrmDeviceSpec::from_env_value("pci:0000:01:00.0").unwrap() {
            DrmDeviceSpec::Pci(b) => assert_eq!(b.as_str(), "0000:01:00.0"),
            other => panic!("expected Pci, got {other:?}"),
        }
    }

    #[test]
    fn pci_env_with_malformed_bdf_returns_error() {
        // Empty after the prefix.
        assert!(DrmDeviceSpec::from_env_value("pci:").is_err());
        // Not hex.
        assert!(DrmDeviceSpec::from_env_value("pci:bogus").is_err());
        // Wrong segment lengths.
        assert!(DrmDeviceSpec::from_env_value("pci:00:01:00.0").is_err());
        assert!(DrmDeviceSpec::from_env_value("pci:0000:1:00.0").is_err());
        assert!(DrmDeviceSpec::from_env_value("pci:0000:01:0.0").is_err());
        // Function digit > 7. Wrapped: BadBdf → BadFunction.
        assert!(matches!(
            DrmDeviceSpec::from_env_value("pci:0000:01:00.8"),
            Err(DrmDeviceSpecParseError::BadBdf(BdfParseError::BadFunction))
        ));
        // Missing function separator.
        assert!(DrmDeviceSpec::from_env_value("pci:0000:01:00").is_err());
    }

    #[test]
    fn non_dev_dri_card_path_rejected() {
        // Path shape validation (review S-1 hardening): the Path arm
        // must NOT accept arbitrary strings — only literal
        // `/dev/dri/cardN` paths. Defense-in-depth against future
        // wirings that might let a less-trusted source set the env.
        for bad in [
            "/etc/shadow",
            "/dev/null",
            "/dev/dri/renderD128", // valid DRM device but not a card
            "/dev/dri/card",       // missing the number
            "/dev/dri/card-foo",   // non-numeric suffix
            "/dev/dri/cardabc",    // hex isn't accepted; must be decimal digits
            "../../etc/passwd",
            "card0",
            "/dev/../etc/shadow",
        ] {
            assert!(
                matches!(
                    DrmDeviceSpec::from_env_value(bad),
                    Err(DrmDeviceSpecParseError::BadPath(_))
                ),
                "path {bad:?} should be rejected"
            );
        }
        // And the canonical shapes pass.
        for good in ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card42"] {
            assert!(
                DrmDeviceSpec::from_env_value(good).is_ok(),
                "path {good:?} should be accepted"
            );
        }
    }

    #[test]
    fn parse_errors_do_not_echo_raw_input() {
        // Review S-3 hardening: BdfParseError's Display must NOT
        // include the offending input string. Defense-in-depth against
        // attacker-controlled bytes reaching journald via the error
        // path.
        let secret = "pci:0000:00:00.f"; // Bad function digit
        let err = DrmDeviceSpec::from_env_value(secret).unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains(secret) && !msg.contains("00.f"),
            "error message echoed raw input: {msg:?}"
        );
        // And a structural-format failure with attacker-shaped input.
        let secret2 = "pci:ATTACKER-CONTROLLED-STRING";
        let err2 = DrmDeviceSpec::from_env_value(secret2).unwrap_err();
        let msg2 = err2.to_string();
        assert!(
            !msg2.contains("ATTACKER"),
            "error message echoed raw input: {msg2:?}"
        );
    }

    #[test]
    fn pci_bdf_lowercase_and_uppercase_hex_both_accepted_normalized_to_lowercase() {
        assert_eq!(
            PciBdf::parse("0000:01:00.0").unwrap().as_str(),
            "0000:01:00.0"
        );
        assert_eq!(
            PciBdf::parse("ABCD:0F:00.0").unwrap().as_str(),
            "abcd:0f:00.0"
        );
        assert_eq!(
            PciBdf::parse("abcd:0f:00.0").unwrap().as_str(),
            "abcd:0f:00.0"
        );
    }

    #[test]
    fn pci_bdf_function_boundaries() {
        // 0..=7 must all parse.
        for f in 0..=7 {
            let s = format!("0000:01:00.{f:x}");
            assert!(PciBdf::parse(&s).is_ok(), "function {f} should parse");
        }
        // 8..=F must reject as BadFunction.
        for f in 8..=15 {
            let s = format!("0000:01:00.{f:x}");
            assert!(
                matches!(PciBdf::parse(&s), Err(BdfParseError::BadFunction)),
                "function {f:x} should be BadFunction"
            );
        }
    }

    #[test]
    fn resolve_path_mode_nonexistent_times_out_after_deadline() {
        let deadline = Duration::from_millis(300);
        let start = Instant::now();
        let r = resolve_drm_device(
            &DrmDeviceSpec::Path(PathBuf::from(
                "/dev/dri/halmasuit-test-definitely-does-not-exist",
            )),
            deadline,
        );
        let elapsed = start.elapsed();
        assert!(
            r.is_err(),
            "should fail for nonexistent path after deadline, got: {r:?}"
        );
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::NotFound);
        // Loop polls every 100ms; deadline 300ms gives ~3 iterations.
        // Total elapsed should be at least the deadline, and well under
        // 1s (no hang).
        assert!(
            elapsed >= deadline,
            "resolver returned before deadline: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "resolver hung past deadline: {elapsed:?}"
        );
    }

    #[test]
    fn resolve_path_mode_existing_returns_immediately() {
        // /dev/null exists on every test host; use it as a stand-in
        // for "an extant path the resolver should accept." (The
        // resolver doesn't validate the path is actually a DRM
        // device — that's `setup_drm_direct`'s job.)
        let start = Instant::now();
        let deadline = Duration::from_millis(500);
        let r = resolve_drm_device(&DrmDeviceSpec::Path(PathBuf::from("/dev/null")), deadline)
            .expect("/dev/null should resolve");
        let elapsed = start.elapsed();
        assert_eq!(r.path, PathBuf::from("/dev/null"));
        // Immediacy assertion: the resolver must NOT sleep when the
        // path already exists. A regression that always sleeps the
        // full deadline (or `RESOLVE_POLL_INTERVAL`) before checking
        // would still produce the right path; this assertion catches
        // that class.
        assert!(
            elapsed < RESOLVE_POLL_INTERVAL,
            "resolver should return without sleeping when path exists; \
             elapsed={elapsed:?} (poll interval={RESOLVE_POLL_INTERVAL:?})"
        );
    }
}
