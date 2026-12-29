# Playback discovery for the opt-in lab

No privileged changes. Discovery belongs in the confined media service.
It never chooses a login, talks to PAM, accepts renderer input, opens a
PCM for I/O or changes device permissions. Keep one provider per seat.
Only the route owner knows whether the **same** confirmed activation
is still live. Withdrawal must discard the queue and close the handle
regardless of the state of discovery.

## Rust API

`halmasuit-devices` is a workspace member. It depends on the existing locked
`nix`, `udev` and test-only `tempfile`. Build with pkg-config and libudev
development files. The default login path needs no new dependency.

* For a trusted graph, feed `Resolver::reconcile(outputs, default, preference)`
  complete ordered snapshots of eligible playback sinks. Use a stable
  endpoint key for `identity`, an ephemeral graph ID for `node` and a
  graph-instance-scoped object serial for `connection`. Include the active
  profile. Invalidate on lost events or graph restart before resync.
  Pinned identity must resolve uniquely, even when a profile is specified.
  Default follows the provider's explicit current node. No choice falls
  back to list order.
* For raw hardware, call `alsa::Monitor::new(seat)` then `refresh(&policy)`
  at startup, on readable `AsFd` and periodically. Reacquire the poll fd
  after each scan. On failure close output and retry with backoff. Check
  `available()` for eligible outputs and `current()` for the selection. Store its token with any opening or live
  handle. A changed token or missing selection requires discard and close
  before reconsidering the live route. Never retain a token across login
  activations, even if the selected device stays attached.
* Open `selection.endpoint.node.hardware_name()` only on the authorized
  playback path. Before writing, call `validate_open(&policy, &token, fd)`
  with the direct hardware PCM descriptor. Require `Ok(true)` and recheck
  the activation. A failed or stale open cannot be retargeted.

The lab already gives a dedicated account access to specific ALSA nodes
and permits AF_UNIX only. Inotify sees devtmpfs changes without adding
netlink access. A fresh scan reconciles delayed udev processing, including
`SOUND_INITIALIZED` from `78-sound-card.rules`. The monitor requires
matching seat metadata and checks existing read/write access on PCM and
control nodes. These are eligibility hints. The actual open can still fail.
An O_PATH pin preserves the selected inode across the open check.

A serial-based preference requires both `ID_SERIAL_SHORT` and `ID_ID`.
Without them, `ID_PATH` can identify a port. Another peripheral on that
port may match. Neither key authenticates hardware. Multiple PCMs sharing
a card key remain ambiguous. A graph provider can supply finer endpoint
keys. Use a confined PipeWire/WirePlumber graph for profile selection,
Bluetooth and desktop defaults. Those policies are tested with synthetic
inventories here. This direct provider does not infer them from ALSA
numbers or inspect a user's graph.

## Output service integration

The [native service](../../../crates/halmasuit-output/src/output.rs)
uses the monitor directly and obtains its current poll fd on every wait.
It holds the hardware descriptor and the token together until withdrawal,
idle suspension, an I/O error or a change of selection.

The earlier [Python fixture](../playback.py) loads [adapter.py](adapter.py) from
the lab package and runs `seat-devices` for the configured seat. The child
inherits no broker or audio fd. Control and revocation have priority.
The receiver can retire PCM independently of playback. An open must match
the current selection and the device descriptor before use.

The private seqpacket stream carries a complete snapshot on change and
once per second. It carries either `-` or six decimal fields
`generation card device st_dev st_ino st_rdev`. Generation is local to
one monitor. Heartbeat expiry closes PCM on dispatch. No timeout proves
cutoff. `Preference::Only` is specific to a fixture with exactly one
permitted output. The VM matches the USB product
and verifies renumbering by occupying its former card slot.

## Focused checks

```sh
cargo test -p halmasuit-devices
python3 -B -m unittest discover -s tests/seat/devices
cargo build -p halmasuit-devices --bin seat-devices
python3 -B tests/seat/devices/isolated.py target/debug/seat-devices \
  "$UMOCKDEV_LIB/libumockdev-preload.so"
```

The last probe requires Nix-store Python, Bubblewrap on PATH, unprivileged
user namespaces and `UMOCKDEV_LIB` pointing to the umockdev library
directory. The sandbox uses private device, sysfs and udev trees. It
exercises the compiled monitor, libudev, inotify and Python receiver with
synthetic nodes. It checks discovery and retirement only. ALSA playback,
exclusive ownership and two-user cutoff need separate integrated proof.
