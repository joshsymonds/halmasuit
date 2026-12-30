#!/usr/bin/env python3
"""Vermissian-side lab runner: boots gnomon into lab UKIs and back.

Per experiment: realise the lab toplevel and UKI from nix-config's `labSystems`
output in gnomon's store (evaluated here, built by gnomon), list the UKI image
on gnomon, sign it with the sbctl db key into a staging path, check the ESP has
room, record the boot entries, default entry, and system generations, install
the UKI as a one-shot ESP entry, reboot, and verify gnomon returns to the
pre-run default with the pre-run record intact.
With --handoff the evaluation and build both run on gnomon using temporary
archives of local halmasuit HEAD and gnomon's nix-config HEAD. This adds the
NVIDIA traces, camera pulse and completed flip timing to halmasuit-production
for one greeter hold with the CRC sampler disabled.
With --gop the same hold measures firmware logo and footer survival at
two points in the UKI stub. The runner omits the BGRT bitmap in this mode.
Leave the greeter untouched while filming. The runner handles the return.
For a real session, log out first and use `just lab-run halmasuit-production --desktop`.
This builds from the same archives with flip timing, hosted niri and DMS, and
no camera pulse or reboot timer. After checking the boot ID, selected entry and
running system, the runner removes the entry, verifies the original default and
generations, saves a boot snapshot and exits. The next normal reboot returns
to the original default. No login or return signal is required.
Before anything is staged, the run points two GC roots on gnomon at the built
images: /nix/var/nix/gcroots/halmasuit-lab/toplevel at the lab toplevel and
/nix/var/nix/gcroots/halmasuit-lab/uki at the lab UKI. Each run replaces existing
links, and the runner never removes them, so a failed or aborted run leaves them
in place. The roots keep the images in gnomon's store until someone removes them.
They are not system generations and create no boot entries.
The lab entry is removed on the way out.
When an experiment checks its lab boot, the runner copies gnomon's firmware and
loader evidence (FPDT, BGRT, boot_params, and the systemd-boot efivars) into the
run's firmware/ directory while the lab entry is up; a file gnomon lacks is noted in
run.log and skipped.
The baseline experiment probes the greetd PAM service on the checked lab boot, once the display
manager is active. The probe refuses, and never starts lab-probe.service, when the resolved
stack of the probed service holds a lockout module (pam_faillock, pam_tally, pam_tally2), when an
auth line lets pam_unix accept a blank password (nullok), or when the stack cannot be resolved.
Otherwise the runner starts lab-probe.service, whose unit types a wrong password into the
greeter, and waits up to 30 seconds after each start for the lab boot's authpriv journal to hold a
pam_unix(<service>:auth) authentication failure for --probe-user. A start that is not matched is
followed by another start, at most 5 starts in all, and no start begins 180 seconds after the
first. probe.json records each start's return code and match, and the probe passes when a start
is matched. A refused or failed probe fails the run after gnomon has returned to its default
entry.
The halmasuit experiment holds the checked lab boot first, then probes the halmasuit PAM service
before the return reboot with the same refusals and starts, without waiting on the display
manager: the passed hold shows the greeter is up. The hold polls the lab boot's journal every 5
seconds for halmasuit.service's greeter event (foreground_changed to greeter), then for the lab
boot's newest entry to be at least 30 seconds past that event on the journal's monotonic clock.
One 300 second deadline covers both waits. When it passes first, the runner notes why in
run.log, starts no probe, records the refusal in probe.json, returns gnomon to its default
entry, collects the journal as usual, and fails the run after the return. A halmasuit probe that
matches a line waits 10 seconds on the runner's clock, then reads halmasuit.service's journal
once more. It passes only when the first greeter_spawned event's pid still exists (`test -d
/proc/PID`) and no greeter_died_pre_auth or greeter_terminated event follows that spawn;
probe.json records the pid, its liveness and that death event. halmasuit-production holds the
lab boot and never probes it.
When the hold passes and a probe or an attended login follows, the runner first stops
lab-crc.service. The sampler's vblank-waiting reads hold the NVIDIA modeset lock and stall
halmasuit's commits; stopping it lets the probe or login run at the driver's own speed, while
the samples from boot through the hold stay in the journal. A failed stop is noted in run.log
and the run goes on.
With `--attended` (accepted only when the experiments are exactly halmasuit), the halmasuit
experiment runs no probe. After the hold it says the greeter is up and waits up to 1800 seconds
for halmasuit.service's lab boot journal to hold both session_opened and
session_client_first_frame, in either order. A journal query that fails counts as not yet. Once
both events are there, the runner says how to return gnomon: `touch` on the `return` file in the
run directory. It then waits for that file with no deadline. The return reboot after a login skips
the graphical-session refusal, because the person's own session is on the lab boot. A hold that
expires, a login wait that reaches its deadline, or a return file that appears before a login
returns gnomon as the other experiments do, and the run fails after the return.
Once gnomon has returned, the runner saves the lab boot's journal as journal.json in the
run directory (`journalctl -b ID -o json --all`). A checked lab boot is known from the boot the
runner saw; otherwise the lab boot is the boot list-boots lists right after the boot the
run started from. A lab boot with no journal, or a journal gnomon cannot give, is noted in
run.log and no journal.json is written; neither changes the run's outcome.

Every remote, local, clock, UDP, and magic-packet effect goes through the `Layer`
and `Clock` objects handed to `Lab`, so test_lab.py runs the whole sequence
against a simulated gnomon.

From before the first build until PASS, FAIL, or the abort has finished, the
runner listens for gnomon's netconsole stream on UDP. Every received line goes
to the run's netconsole.log, prefixed with the time vermissian received it.

A run refuses before it installs anything, and again before each reboot it
issues, while a graphical user session (Class=user, Type wayland, x11, or mir)
is logged in; the attended return reboot after a login is the one exception. Any
failure after the install removes the lab entry and clears the one-shot before the
runner exits.
"""

from __future__ import annotations

import argparse
import base64
import json
import math
import re
import shlex
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import NamedTuple, Protocol, TypeVar

import pam_stack

T = TypeVar("T")
REPO_ROOT = Path(__file__).resolve().parents[2]
GNOMON = "gnomon"
LAB_ENTRY = "halmasuit-lab.efi"
ESP_ENTRY = f"/boot/EFI/Linux/{LAB_ENTRY}"
STAGED_DIR = "/var/lib/halmasuit-lab"
STAGED = f"{STAGED_DIR}/{LAB_ENTRY}"
GC_ROOT_DIR = "/nix/var/nix/gcroots/halmasuit-lab"
GC_TOPLEVEL = f"{GC_ROOT_DIR}/toplevel"
GC_UKI = f"{GC_ROOT_DIR}/uki"
BOOT_ID_FILE = "/proc/sys/kernel/random/boot_id"
SELECTED_VAR = "/sys/firmware/efi/efivars/LoaderEntrySelected-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
LOADER_GUID = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
FIRMWARE_ROOT = "/sys/firmware/"
BOOT_PARAMS_DATA = "/sys/kernel/boot_params/data"
# Copied from gnomon while the lab entry is up; the run-directory layout is frozen (E1-D6).
FIRMWARE_FILES = (
    "/sys/firmware/acpi/tables/FPDT",
    "/sys/firmware/acpi/fpdt/boot/firmware_start_ns",
    "/sys/firmware/acpi/fpdt/boot/bootloader_load_ns",
    "/sys/firmware/acpi/fpdt/boot/bootloader_launch_ns",
    "/sys/firmware/acpi/fpdt/boot/exitbootservice_start_ns",
    "/sys/firmware/acpi/fpdt/boot/exitbootservice_end_ns",
    "/sys/firmware/acpi/bgrt/status",
    "/sys/firmware/acpi/bgrt/type",
    "/sys/firmware/acpi/bgrt/version",
    "/sys/firmware/acpi/bgrt/xoffset",
    "/sys/firmware/acpi/bgrt/yoffset",
    "/sys/firmware/acpi/bgrt/image",
    BOOT_PARAMS_DATA,
    f"/sys/firmware/efi/efivars/LoaderTimeInitUSec-{LOADER_GUID}",
    f"/sys/firmware/efi/efivars/LoaderTimeExecUSec-{LOADER_GUID}",
    f"/sys/firmware/efi/efivars/LoaderFirmwareInfo-{LOADER_GUID}",
)
ESP_MARGIN_BYTES = 200 * 1024 * 1024
GRAPHICAL_TYPES = frozenset({"wayland", "x11", "mir"})
MAC_PATTERN = re.compile(r"[0-9a-f]{2}(:[0-9a-f]{2}){5}")
POLL_SECONDS = 5
BOOT_DEADLINE_SECONDS = 900
SHUTDOWN_DEADLINE_SECONDS = 600
DISPLAY_DEADLINE_SECONDS = 300
REMOTE_TIMEOUT_SECONDS = 120
MAGIC_PORT = 9
NETCONSOLE_PORT = 6666
NETCONSOLE_LOG = "netconsole.log"
UDP_MAX_DATAGRAM = 65535
LISTEN_POLL_SECONDS = 0.2
PAM_DIR = "/etc/pam.d/"
GREETD_SERVICE = "greetd"
PROBE_UNIT = "lab-probe.service"
SAMPLER_UNIT = "lab-crc.service"
PROBE_MAX_STARTS = 5
PROBE_WAIT_SECONDS = 30
PROBE_DEADLINE_SECONDS = 180
AUTHPRIV_FACILITY = 10
DEFAULT_PROBE_USER = "joshsymonds"
HALMASUIT_SERVICE = "halmasuit"
HALMASUIT_UNIT = "halmasuit.service"
GREETER_SETTLE_SECONDS = 10
GREETER_DEATH_EVENTS = frozenset({"greeter_died_pre_auth", "greeter_terminated"})
HOLD_DEADLINE_SECONDS = 300
HOLD_AFTER_GREETER_SECONDS = 30
MICROSECONDS_PER_SECOND = 1_000_000
RETURN_FILE = "return"
ATTENDED_LOGIN_DEADLINE_SECONDS = 1800
LOGIN_EVENTS = frozenset({"session_opened", "session_client_first_frame"})
ATTENDED_REFUSAL = "--attended needs exactly the halmasuit experiment"


class LabError(Exception):
    """A lab step failed or refused; the queue stops at the first one."""


class Result(NamedTuple):
    returncode: int
    stdout: str
    stderr: str


DatagramSink = Callable[[datetime, bytes], None]


class NetconsoleListener(Protocol):
    def stop(self) -> None: ...


class Layer(Protocol):
    """Every effect the runner has on the outside world."""

    def local(self, argv: Sequence[str]) -> Result: ...

    def remote(self, argv: Sequence[str]) -> Result: ...

    def wake(self, mac: str) -> None: ...

    def netconsole(self, port: int, on_datagram: DatagramSink) -> NetconsoleListener: ...


class Clock(Protocol):
    def monotonic(self) -> float: ...

    def sleep(self, seconds: float) -> None: ...

    def stamp(self) -> str: ...


class SystemLayer:
    """The real effects: local processes, ssh to the gnomon alias, UDP broadcast and listen."""

    def local(self, argv: Sequence[str]) -> Result:
        return _capture(list(argv), timeout=None)

    def remote(self, argv: Sequence[str]) -> Result:
        # ssh hands its remote side to gnomon's shell as one string; shlex.join
        # quotes each word for that shell.
        return _capture(
            ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", GNOMON, shlex.join(argv)],
            timeout=REMOTE_TIMEOUT_SECONDS,
        )

    def wake(self, mac: str) -> None:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
            sock.sendto(magic_packet(mac), ("255.255.255.255", MAGIC_PORT))

    def netconsole(self, port: int, on_datagram: DatagramSink) -> NetconsoleListener:
        return UdpListener(_bind_udp(port), on_datagram)


def _bind_udp(port: int) -> socket.socket:
    """A UDP socket on every IPv4 address at `port`, polled so a stop() never blocks long."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        sock.bind(("", port))
    except OSError as err:
        sock.close()
        raise LabError(f"cannot listen for netconsole on UDP port {port}: {err}") from err
    sock.settimeout(LISTEN_POLL_SECONDS)
    return sock


class UdpListener:
    """Receives datagrams on a background thread until stop().

    A failure on the thread (a closed socket or a callback error) is raised by stop(),
    so a broken listener fails the run instead of silently dropping kernel log lines.
    """

    def __init__(self, sock: socket.socket, on_datagram: DatagramSink) -> None:
        self._sock = sock
        self._on_datagram = on_datagram
        self._stopping = threading.Event()
        self._failure: Exception | None = None
        self._thread = threading.Thread(target=self._receive, name="netconsole", daemon=True)
        self._thread.start()

    def _receive(self) -> None:
        try:
            while not self._stopping.is_set():
                try:
                    datagram, _ = self._sock.recvfrom(UDP_MAX_DATAGRAM)
                except TimeoutError:
                    continue
                self._on_datagram(datetime.now(timezone.utc), datagram)
        except Exception as err:
            self._failure = err

    def stop(self) -> None:
        self._stopping.set()
        self._thread.join()
        self._sock.close()
        if self._failure is not None:
            raise LabError(f"netconsole listener failed: {self._failure}") from self._failure


class NetconsoleLog:
    """A run's netconsole.log: every received line, prefixed with its receive time."""

    def __init__(self, path: Path) -> None:
        self._file = path.open("a", encoding="utf-8")

    def record(self, received: datetime, datagram: bytes) -> None:
        stamp = received.isoformat(timespec="microseconds")
        lines = datagram.split(b"\n")
        if lines[-1] == b"":
            lines.pop()
        for line in lines:
            text = line.decode("utf-8", errors="replace")
            self._file.write(f"{stamp} {text}\n")
        self._file.flush()

    def close(self) -> None:
        self._file.close()


class SystemClock:
    def monotonic(self) -> float:
        return time.monotonic()

    def sleep(self, seconds: float) -> None:
        time.sleep(seconds)

    def stamp(self) -> str:
        return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def _capture(argv: list[str], timeout: float | None) -> Result:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, check=False, timeout=timeout)
    except subprocess.TimeoutExpired:
        return Result(124, "", f"timed out after {timeout} seconds")
    return Result(done.returncode, done.stdout, done.stderr)


@dataclass(frozen=True)
class Plan:
    """What an experiment expects gnomon to do after the reboot into the lab entry."""

    lab_boot_checked: bool  # the lab entry must be seen booting before the return reboot
    poweroff: bool  # gnomon powers off and returns on wake-on-LAN
    probe_service: str | None  # the PAM service probed with a wrong password on the checked lab boot
    hold: bool  # the checked lab boot is held until the greeter event is 30 s old, before the return reboot


EXPERIMENTS: dict[str, Plan] = {
    "baseline": Plan(lab_boot_checked=True, poweroff=False, probe_service=GREETD_SERVICE, hold=False),
    "fault-initrd": Plan(lab_boot_checked=False, poweroff=False, probe_service=None, hold=False),
    "fault-hang": Plan(lab_boot_checked=False, poweroff=False, probe_service=None, hold=False),
    "fault-panic": Plan(lab_boot_checked=False, poweroff=False, probe_service=None, hold=False),
    "fault-poweroff": Plan(lab_boot_checked=False, poweroff=True, probe_service=None, hold=False),
    "halmasuit": Plan(lab_boot_checked=True, poweroff=False, probe_service=HALMASUIT_SERVICE, hold=True),
    "halmasuit-production": Plan(lab_boot_checked=True, poweroff=False, probe_service=None, hold=True),
}


@dataclass(frozen=True)
class Record:
    """The boot state gnomon must still show after a run."""

    entries: tuple[str, ...]
    default: str
    generations: tuple[int, ...]


def magic_packet(mac: str) -> bytes:
    """The Wake-on-LAN payload: six 0xff bytes, then the MAC sixteen times."""
    return b"\xff" * 6 + bytes.fromhex(mac.replace(":", "")) * 16


def parse_bootctl_list(listing: str) -> tuple[list[str], str]:
    """Entry ids in listing order, and the one entry bootctl marks as default.

    Reads `bootctl list --json=short`. isDefault names the entry the loader
    boots next, so a one-shot entry is the one marked while a one-shot is set.
    Entries are the type1/type2 records on disk; `loader` records (reported by
    the boot loader at this boot, absent on disk) and `auto` records are not.
    """
    try:
        records = json.loads(listing)
    except json.JSONDecodeError as err:
        raise LabError(f"bootctl list printed no JSON: {err}") from err
    if not isinstance(records, list) or not all(
        isinstance(record, dict) and isinstance(record.get("id"), str) for record in records
    ):
        raise LabError("bootctl list JSON is not a list of entries with ids")
    entries = [record["id"] for record in records if record.get("type") in ("type1", "type2")]
    defaults = [record["id"] for record in records if record.get("isDefault") is True]
    if len(defaults) != 1:
        raise LabError(f"bootctl list names {len(defaults)} default entries, expected exactly one")
    return entries, defaults[0]


def parse_boot_list(listing: str) -> list[str]:
    """Boot ids in chronological order, as `journalctl --list-boots -o json` prints them."""
    try:
        records = json.loads(listing)
    except json.JSONDecodeError as err:
        raise LabError(f"journalctl --list-boots printed no JSON: {err}") from err
    if not isinstance(records, list) or not all(
        isinstance(record, dict) and isinstance(record.get("boot_id"), str) for record in records
    ):
        raise LabError("journalctl --list-boots JSON is not a list of boots with ids")
    return [record["boot_id"] for record in records]


def _boot_key(boot: str) -> str:
    """A boot id with its dashes removed and lowercased, so list-boots and /proc ids compare equal."""
    return boot.replace("-", "").lower()


def parse_generations(profiles: str) -> tuple[int, ...]:
    numbers = []
    for name in profiles.split():
        match = re.fullmatch(r"system-(\d+)-link", name)
        if match:
            numbers.append(int(match.group(1)))
    return tuple(sorted(numbers))


def _firmware_destination(remote: str) -> Path:
    """Where a firmware file lands in the run directory: firmware/<path under /sys/firmware>."""
    if remote == BOOT_PARAMS_DATA:
        return Path("firmware/boot_params/data")
    return Path("firmware") / remote.removeprefix(FIRMWARE_ROOT)


def _int(text: str, what: str) -> int:
    try:
        return int(text)
    except ValueError as err:
        raise LabError(f"could not read {what} from {text!r}") from err


def _last_line(text: str) -> str:
    lines = [line for line in text.splitlines() if line.strip()]
    return lines[-1] if lines else ""


def _journal_records(text: str) -> list[dict]:
    """The entries of `journalctl -o json` output, one JSON object per line."""
    records = []
    for line in text.splitlines():
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError as err:
            raise LabError(f"journalctl printed a line that is not JSON: {err}") from err
        if not isinstance(record, dict):
            raise LabError("journalctl printed a line that is not a JSON object")
        records.append(record)
    return records


def _halmasuit_event(record: dict) -> dict | None:
    """The Event a journal entry carries, or None for an entry that is not a halmasuit Event.

    halmasuit's tracing-JSON line carries the Event as a JSON string in fields.json. Any other
    entry, from another unit or a plain or non-JSON halmasuit line, carries none.
    """
    if record.get("_SYSTEMD_UNIT") != HALMASUIT_UNIT or not isinstance(record.get("MESSAGE"), str):
        return None
    try:
        event = json.loads(json.loads(record["MESSAGE"])["fields"]["json"])
    except (json.JSONDecodeError, KeyError, TypeError):
        return None
    return event if isinstance(event, dict) else None


def _is_greeter_event(record: dict) -> bool:
    """Whether a journal entry is halmasuit's greeter Event: foreground_changed to greeter."""
    event = _halmasuit_event(record)
    return event is not None and event.get("event") == "foreground_changed" and event.get("to") == "greeter"


def _probe_marker(service: str) -> str:
    """The authpriv text pam_unix writes for a wrong password typed at the service's greeter."""
    return f"pam_unix({service}:auth): authentication failure"


def _monotonic_us(record: dict) -> int:
    """A journal entry's monotonic time in microseconds."""
    stamp = record.get("__MONOTONIC_TIMESTAMP")
    if not isinstance(stamp, str):
        raise LabError("journal entry has no __MONOTONIC_TIMESTAMP")
    return _int(stamp, "journal monotonic time")


def _ok(result: Result, what: str) -> str:
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip() or "no output"
        raise LabError(f"{what} failed (rc {result.returncode}): {detail}")
    return result.stdout


def _compare(pre: Record, post: Record) -> None:
    mismatches = []
    if post.entries != pre.entries:
        mismatches.append(f"entries {list(pre.entries)} became {list(post.entries)}")
    if post.default != pre.default:
        mismatches.append(f"default {pre.default} became {post.default}")
    if post.generations != pre.generations:
        mismatches.append(f"generations {list(pre.generations)} became {list(post.generations)}")
    if mismatches:
        raise LabError("post-run record mismatch: " + "; ".join(mismatches))


class RunLog:
    """One directory per experiment run: a readable log and the pre-run record."""

    def __init__(self, root: Path, stamp: str, name: str, emit: Callable[[str], None]) -> None:
        self.directory = root / f"{stamp}-{name}"
        self.directory.mkdir(mode=0o700, parents=True, exist_ok=False)
        self._emit = emit

    def say(self, message: str) -> None:
        self._emit(message)
        with (self.directory / "run.log").open("a", encoding="utf-8") as log:
            log.write(message + "\n")

    def save(self, filename: str, data: dict) -> None:
        (self.directory / filename).write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


class Lab:
    def __init__(
        self,
        layer: Layer,
        clock: Clock,
        *,
        repo_root: Path,
        nix_config: Path,
        state_root: Path,
        wol_iface: str,
        display_manager: str,
        netconsole_port: int,
        probe_user: str,
        emit: Callable[[str], None],
    ) -> None:
        self.layer = layer
        self.clock = clock
        self.repo_root = repo_root
        self.nix_config = nix_config
        self.state_root = state_root
        self.wol_iface = wol_iface
        self.display_manager = display_manager
        self.netconsole_port = netconsole_port
        self.probe_user = probe_user
        self.emit = emit

    def run_experiment(
        self, name: str, attended: bool = False, *, handoff: bool = False, desktop: bool = False, gop: bool = False,
        matched: bool = False, continuity: bool = False, staged: bool = False
    ) -> None:
        plan = EXPERIMENTS[name]
        run = RunLog(self.state_root, self.clock.stamp(), name, self.emit)
        netconsole = NetconsoleLog(run.directory / NETCONSOLE_LOG)
        listener: NetconsoleListener | None = None
        installed = False
        try:
            listener = self.layer.netconsole(self.netconsole_port, netconsole.record)
            head = self._head_rev()
            run.say(f"experiment {name} from halmasuit {head}")
            if handoff or desktop or gop or matched or continuity:
                toplevel, uki = self._build_handoff(run, head, desktop, gop, matched, continuity, staged)
            else:
                toplevel = self._build(name, "toplevel", head)
                uki = self._build(name, "uki", head)
            self._point_gc_roots(toplevel, uki)
            image = self._uki_image(uki)
            self._stage(image)
            if not desktop:
                self._remove_entry()
            self._check_esp_room(image)
            listing, pre = self._record()
            run.say(f"pre-run bootctl list:\n{listing.rstrip()}")
            if desktop and LAB_ENTRY in pre.entries:
                raise LabError(f"refusing to replace existing {LAB_ENTRY}")
            boot_before = self._require_boot_id()
            mac = self._read_mac() if plan.poweroff else None
            run.save(
                "record.json",
                {
                    "boot_before": boot_before,
                    "entries": list(pre.entries),
                    "default": pre.default,
                    "generations": list(pre.generations),
                    "wol_mac": mac,
                },
            )
            self._refuse_if_graphical("refusing before install")
            installed = True
            self._install(pre)
            run.say(f"installed {LAB_ENTRY} as the one-shot")
            self._refuse_if_graphical("refusing before reboot")
            self._reboot()
            booted_from = boot_before
            lab_boot: str | None = None
            probe: dict | None = None
            probe_problem: str | None = None
            hold_reason: str | None = None
            attended_reason: str | None = None
            signalled_after_login = False
            if plan.lab_boot_checked:
                lab_boot = self._await_boot("lab entry to boot", boot_before, LAB_ENTRY)
                booted_from = lab_boot
                run.say(f"lab entry booted as {lab_boot}")
                if desktop:
                    current = _ok(self.layer.remote(["readlink", "/run/current-system"]), "current system").strip()
                    if current != toplevel:
                        raise LabError(f"booted {current}, expected {toplevel}")
                    self._remove_entry()
                    installed = False
                    _compare(pre, self._record()[1])
                    run.say(f"one-shot removed, default {pre.default} and generations verified")
                    self._collect_firmware(run)
                    self._collect_journal(run, lab_boot)
                    run.say(f"leaving the desktop running, boot snapshot in {run.directory}")
                    run.say("PASS")
                    return
                self._collect_firmware(run, include_bitmap=not gop)
                if plan.hold:
                    hold_reason = self._hold()
                    if hold_reason is not None:
                        run.say(f"hold expired: {hold_reason}; returning gnomon to {pre.default}")
                    else:
                        if attended or plan.probe_service is not None:
                            self._stop_sampler(run)
                        if attended:
                            signal = (run.directory / RETURN_FILE).resolve()
                            attended_reason = self._attended_wait(run, signal)
                            if attended_reason is not None:
                                reason = f"no attended login: {attended_reason}"
                                run.say(f"{reason}; returning gnomon to {pre.default}")
                            signalled_after_login = attended_reason is None
                if plan.probe_service is not None and not attended:
                    probe, probe_problem = self._probe(run, plan.probe_service, plan.hold, hold_reason)
                    run.save("probe.json", probe)
                if not signalled_after_login:
                    self._refuse_if_graphical("refusing before return reboot")
                self._reboot()
            if plan.poweroff:
                self._await_power_off()
                run.say("gnomon powered off; sending wake-on-LAN")
                returned = self._await_boot(
                    "default entry after wake-on-LAN", booted_from, pre.default, wake_mac=mac
                )
            else:
                returned = self._await_boot("default entry to return", booted_from, pre.default)
            run.say(f"gnomon returned to {pre.default} as {returned}")
            if lab_boot is None:
                lab_boot = self._lab_boot_after(run, boot_before, returned)
            if lab_boot is not None:
                self._collect_journal(run, lab_boot)
            self._await_display_manager()
            self._remove_entry()
            _, post = self._record()
            _compare(pre, post)
            if hold_reason is not None:
                raise LabError("lab boot hold expired before the return reboot")
            if attended_reason is not None:
                raise LabError(f"attended login did not happen: {attended_reason}")
            if probe is not None:
                self._check_probe(probe, probe_problem)
            run.say("PASS")
        except BaseException as err:
            run.say(f"FAIL: {err}")
            if installed:
                self._abort(run)
            raise
        finally:
            if listener is not None:
                listener.stop()
            netconsole.close()

    def _head_rev(self) -> str:
        return _ok(
            self.layer.local(["git", "-C", str(self.repo_root), "rev-parse", "HEAD"]),
            "git rev-parse HEAD",
        ).strip()

    def _build_handoff(self, run: RunLog, head: str, desktop: bool, gop: bool, matched: bool,
                       continuity: bool = False, staged: bool = False) -> tuple[str, str]:
        command = ["bash", str(self.repo_root / "tests/hw/build-handoff.sh"), str(self.repo_root), head]
        if desktop:
            patch = self.layer.local(["git", "-C", str(self.repo_root), "show", f"{head}:tests/lib/desktop.patch"])
            (run.directory / "desktop.patch").write_text(_ok(patch, "read desktop patch"), encoding="utf-8")
            command.append("--staged-desktop" if staged else "--continuity-desktop" if continuity else "--desktop")
        elif gop:
            command.append("--gop")
        elif matched:
            command.append("--matched")
        elif continuity:
            command.append("--continuity")
        paths = _ok(self.layer.local(command), "Gnomon handoff build").splitlines()
        if desktop:
            if not paths or not re.fullmatch("[0-9a-f]{40}", paths[0]):
                raise LabError("desktop build did not report the nix-config revision")
            run.say(f"desktop build from nix-config {paths.pop(0)}")
        if len(paths) != 2 or any(not p.startswith("/nix/store/") for p in paths):
            raise LabError(f"expected handoff toplevel and UKI, got {paths!r}")
        toplevel, uki = paths
        mode = "desktop" if desktop else "GOP survival" if gop else "camera handoff"
        if matched:
            mode = "matched raster"
        elif staged:
            mode = "staged display timing desktop"
        elif continuity:
            mode = "firmware dissolve and retained DP-3" + (" desktop" if desktop else "")
        run.say(f"{mode} build: {toplevel} {uki}")
        return toplevel, uki

    def _build(self, name: str, kind: str, head: str) -> str:
        installable = f"{self.nix_config}#labSystems.gnomon.{name}.config.system.build.{kind}"
        out = _ok(
            self.layer.local(
                [
                    "nix",
                    "build",
                    "--eval-store",
                    "auto",
                    "--store",
                    f"ssh-ng://{GNOMON}",
                    "--no-link",
                    "--print-out-paths",
                    installable,
                    "--override-input",
                    "halmasuit",
                    f"git+file://{self.repo_root}?rev={head}",
                ]
            ),
            f"nix build {name} {kind}",
        ).strip()
        if not out.startswith("/nix/store/"):
            raise LabError(f"nix build {name} {kind} printed no store path: {out!r}")
        return out

    def _point_gc_roots(self, toplevel: str, uki: str) -> None:
        _ok(
            self.layer.remote(["sudo", "-n", "install", "-d", "-m", "0755", GC_ROOT_DIR]),
            "create GC root directory",
        )
        _ok(
            self.layer.remote(["sudo", "-n", "ln", "-sfnT", toplevel, GC_TOPLEVEL]),
            "point toplevel GC root",
        )
        _ok(self.layer.remote(["sudo", "-n", "ln", "-sfnT", uki, GC_UKI]), "point uki GC root")

    def _uki_image(self, uki: str) -> str:
        """The one .efi image inside the UKI store directory."""
        names = _ok(self.layer.remote(["ls", "-1", uki]), f"list {uki}").split()
        images = [name for name in names if name.endswith(".efi")]
        if len(images) != 1:
            raise LabError(f"{uki} holds {len(images)} .efi images, expected exactly one")
        return f"{uki}/{images[0]}"

    def _stage(self, image: str) -> None:
        _ok(
            self.layer.remote(["sudo", "-n", "install", "-d", "-m", "0700", STAGED_DIR]),
            "create staging directory",
        )
        _ok(
            self.layer.remote(["sudo", "-n", "sbctl", "sign", "-o", STAGED, image]),
            "sbctl sign",
        )

    def _remove_entry(self) -> None:
        _ok(self.layer.remote(["sudo", "-n", "rm", "-f", ESP_ENTRY]), "remove lab entry")

    def _check_esp_room(self, image: str) -> None:
        free = _int(
            _last_line(_ok(self.layer.remote(["df", "-B1", "--output=avail", "/boot"]), "df /boot")),
            "ESP free bytes",
        )
        size = _int(_ok(self.layer.remote(["stat", "-c", "%s", image]), "stat UKI image").strip(), "UKI size")
        need = size + ESP_MARGIN_BYTES
        if free < need:
            raise LabError(f"ESP has {free} bytes free; need {need} ({size} image + 200 MiB margin)")

    def _bootctl_listing(self) -> str:
        return _ok(
            self.layer.remote(["sudo", "-n", "bootctl", "list", "--json=short"]), "bootctl list"
        )

    def _record(self) -> tuple[str, Record]:
        listing = self._bootctl_listing()
        entries, default = parse_bootctl_list(listing)
        profiles = _ok(self.layer.remote(["ls", "-1", "/nix/var/nix/profiles"]), "list system profiles")
        return listing, Record(tuple(entries), default, parse_generations(profiles))

    def _install(self, pre: Record) -> None:
        _ok(self.layer.remote(["sudo", "-n", "cp", STAGED, ESP_ENTRY]), "install lab entry")
        # Checked before set-oneshot: once a one-shot is set, bootctl names it as default.
        _, default = parse_bootctl_list(self._bootctl_listing())
        if default != pre.default:
            raise LabError(
                f"bootctl names {default} as default after install; "
                f"pre-run default was {pre.default}"
            )
        _ok(self.layer.remote(["sudo", "-n", "bootctl", "set-oneshot", LAB_ENTRY]), "set one-shot")

    def _refuse_if_graphical(self, when: str) -> None:
        listing = _ok(
            self.layer.remote(["loginctl", "list-sessions", "--no-legend"]),
            "loginctl list-sessions",
        )
        for line in listing.splitlines():
            fields = line.split()
            if not fields:
                continue
            session = fields[0]
            props = _ok(
                self.layer.remote(["loginctl", "show-session", session, "-p", "Class", "-p", "Type"]),
                f"loginctl show-session {session}",
            )
            values: dict[str, str] = {}
            for prop in props.splitlines():
                key, _, value = prop.partition("=")
                values[key] = value
            if values.get("Class") == "user" and values.get("Type") in GRAPHICAL_TYPES:
                raise LabError(
                    f"{when}: session {session} is a logged-in {values['Type']} user session"
                )

    def _reboot(self) -> None:
        result = self.layer.remote(["sudo", "-n", "systemctl", "reboot"])
        # ssh exits 255 when the connection drops as the reboot begins.
        if result.returncode not in (0, 255):
            raise LabError(f"reboot failed (rc {result.returncode}): {result.stderr.strip()}")

    def _boot_id(self) -> str | None:
        result = self.layer.remote(["cat", BOOT_ID_FILE])
        boot = result.stdout.strip()
        return boot if result.returncode == 0 and boot else None

    def _require_boot_id(self) -> str:
        boot = self._boot_id()
        if boot is None:
            raise LabError("gnomon is not reachable over ssh before the run")
        return boot

    def _selected(self) -> str | None:
        selected_cmd = f"tail -c +5 {SELECTED_VAR} | iconv -f UTF-16LE -t UTF-8"
        result = self.layer.remote(["sudo", "-n", "sh", "-c", selected_cmd])
        return result.stdout.strip("\x00 \t\r\n") if result.returncode == 0 else None

    def _read_mac(self) -> str:
        mac = _ok(
            self.layer.remote(["cat", f"/sys/class/net/{self.wol_iface}/address"]),
            f"read MAC of {self.wol_iface}",
        ).strip()
        if not MAC_PATTERN.fullmatch(mac):
            raise LabError(f"unexpected MAC {mac!r} for {self.wol_iface}")
        return mac

    def _poll(self, what: str, check: Callable[[], T | None], deadline: float) -> T:
        started = self.clock.monotonic()
        while True:
            value = check()
            if value is not None:
                return value
            if self.clock.monotonic() - started >= deadline:
                raise LabError(f"timed out after {deadline:.0f} seconds waiting for {what}")
            self.clock.sleep(POLL_SECONDS)

    def _await_boot(self, what: str, before: str, entry: str, wake_mac: str | None = None) -> str:
        """Wait for a boot other than `before` that selected `entry`; return its boot id.

        With wake_mac set, a magic packet is sent on every poll while gnomon is unreachable.
        """

        def booted() -> str | None:
            boot = self._boot_id()
            if boot is None:
                if wake_mac is not None:
                    self.layer.wake(wake_mac)
                return None
            if boot != before and self._selected() == entry:
                return boot
            return None

        return self._poll(what, booted, BOOT_DEADLINE_SECONDS)

    def _await_power_off(self) -> None:
        self._poll(
            "gnomon to power off",
            lambda: True if self._boot_id() is None else None,
            SHUTDOWN_DEADLINE_SECONDS,
        )

    def _await_display_manager(self) -> None:
        def active() -> bool | None:
            result = self.layer.remote(["systemctl", "is-active", self.display_manager])
            return True if result.returncode == 0 and result.stdout.strip() == "active" else None

        self._poll(f"{self.display_manager} to become active", active, DISPLAY_DEADLINE_SECONDS)

    def _probe(
        self, run: RunLog, service: str, held: bool, hold_reason: str | None
    ) -> tuple[dict, str | None]:
        """Type a wrong password into the service's greeter on the lab boot and record what the journal shows.

        A held boot checks the greeter after a matched line. The second value is why that check could
        not complete, or None; the caller fails the run with it after the return reboot.
        """
        probe: dict = {
            "service": service,
            "pam_files": None,
            "pam_modules": None,
            "lockout": None,
            "nullok_auth": None,
            "refused": None,
            "started": False,
            "unit_returncode": None,
            "attempts": [],
            "matched": None,
            "passed": False,
        }
        if held:
            probe.update({"greeter_pid": None, "greeter_alive": None, "greeter_death": None})
        if hold_reason is not None:
            probe["refused"] = f"lab boot hold expired: {hold_reason}"
            return probe, None
        if not held:
            try:
                self._await_display_manager()
            except LabError as err:
                probe["refused"] = f"greeter not active: {err}"
                return probe, None
        try:
            stack = pam_stack.resolve(service, self._read_pam_file)
        except pam_stack.PamStackError as err:
            probe["refused"] = f"cannot resolve the {service} PAM stack: {err}"
            return probe, None
        probe["pam_files"] = list(stack.files)
        probe["pam_modules"] = list(stack.modules)
        probe["lockout"] = list(stack.lockout)
        probe["nullok_auth"] = list(stack.nullok_auth)
        if stack.lockout:
            probe["refused"] = f"{service} PAM stack holds lockout module(s): {', '.join(stack.lockout)}"
            return probe, None
        if stack.nullok_auth:
            probe["refused"] = (
                f"{service} PAM stack lets pam_unix accept a blank password (nullok on auth): "
                f"{'; '.join(stack.nullok_auth)}"
            )
            return probe, None
        probe["started"] = True
        first_start = self.clock.monotonic()
        for number in range(PROBE_MAX_STARTS):
            if number and self.clock.monotonic() - first_start >= PROBE_DEADLINE_SECONDS:
                break
            attempt = self._probe_start(run, service)
            probe["attempts"].append(attempt)
            if attempt["matched"] is not None:
                break
        last = probe["attempts"][-1]
        probe["unit_returncode"] = last["unit_returncode"]
        probe["matched"] = last["matched"]
        problem = None
        if held and probe["matched"] is not None:
            problem = self._check_greeter(probe)
        if held:
            probe["passed"] = (
                probe["matched"] is not None
                and probe["greeter_alive"] is True
                and probe["greeter_death"] is None
            )
        else:
            probe["passed"] = probe["matched"] is not None
        return probe, problem

    def _check_greeter(self, probe: dict) -> str | None:
        """Record the greeter's pid, liveness and death on a held boot's probe.

        Waits GREETER_SETTLE_SECONDS on the clock after the matched line, then reads halmasuit's
        lab boot journal once. Returns why the greeter could not be checked, or None.
        """
        self.clock.sleep(GREETER_SETTLE_SECONDS)
        try:
            events = [event for event in map(_halmasuit_event, self._halmasuit_records()) if event is not None]
        except LabError as err:
            return str(err)
        spawn_index = next(
            (index for index, event in enumerate(events) if event.get("event") == "greeter_spawned"), None
        )
        if spawn_index is None:
            return None
        spawn = events[spawn_index]
        pid = spawn.get("pid")
        if not isinstance(pid, int) or isinstance(pid, bool):
            return f"greeter_spawned event has no integer pid: {json.dumps(spawn)}"
        probe["greeter_pid"] = pid
        probe["greeter_death"] = next(
            (event for event in events[spawn_index + 1 :] if event.get("event") in GREETER_DEATH_EVENTS), None
        )
        result = self.layer.remote(["test", "-d", f"/proc/{pid}"])
        if result.returncode not in (0, 1):
            detail = result.stderr.strip() or "no output"
            return f"liveness check of greeter pid {pid} failed (rc {result.returncode}): {detail}"
        probe["greeter_alive"] = result.returncode == 0
        return None

    def _probe_start(self, run: RunLog, service: str) -> dict:
        """Start lab-probe.service once, then wait up to PROBE_WAIT_SECONDS for the probe user's marker line."""
        start = self.layer.remote(["sudo", "-n", "systemctl", "start", PROBE_UNIT])
        attempt: dict = {"unit_returncode": start.returncode, "matched": None}
        marker = _probe_marker(service)
        try:
            attempt["matched"] = self._poll(
                f"{marker} for {self.probe_user} in the lab boot journal",
                lambda: self._probe_line(marker),
                PROBE_WAIT_SECONDS,
            )
        except LabError as err:
            run.say(f"probe: {err}")
        return attempt

    def _read_pam_file(self, name: str) -> str | None:
        """One /etc/pam.d file on gnomon, or None when it does not exist; any other failure raises."""
        result = self.layer.remote(["cat", f"{PAM_DIR}{name}"])
        if result.returncode == 0:
            return result.stdout
        if result.returncode == 1 and "No such file or directory" in result.stderr:
            return None
        detail = result.stderr.strip() or "no output"
        raise pam_stack.PamStackError(f"cannot read {PAM_DIR}{name} (rc {result.returncode}): {detail}")

    def _probe_line(self, marker: str) -> str | None:
        """The lab boot's authpriv line for the probe user's failure at the marker's service, or None while it is absent."""
        journal = _ok(
            self.layer.remote(
                [
                    "sudo",
                    "-n",
                    "journalctl",
                    "-b",
                    "0",
                    "-o",
                    "cat",
                    "--no-pager",
                    f"SYSLOG_FACILITY={AUTHPRIV_FACILITY}",
                ]
            ),
            "read the lab boot's authpriv journal",
        )
        token = f"user={self.probe_user}"
        for line in journal.splitlines():
            if marker in line and token in line.split():
                return line
        return None

    def _check_probe(self, probe: dict, problem: str | None) -> None:
        if probe["refused"] is not None:
            raise LabError(f"probe refused: {probe['refused']}")
        if probe["passed"]:
            return
        marker = _probe_marker(probe["service"])
        if probe["matched"] is None:
            raise LabError(
                f"probe did not pass: no '{marker}' line for {self.probe_user} in the lab boot journal"
            )
        if problem is not None:
            raise LabError(f"probe did not pass: {problem}")
        if probe["greeter_pid"] is None:
            raise LabError("probe did not pass: no greeter_spawned event in the lab boot journal")
        if probe["greeter_death"] is not None:
            raise LabError(
                f"probe did not pass: greeter pid {probe['greeter_pid']} has a death event after its spawn: "
                f"{json.dumps(probe['greeter_death'])}"
            )
        raise LabError(f"probe did not pass: greeter pid {probe['greeter_pid']} is not running")

    def _stop_sampler(self, run: RunLog) -> None:
        """Stops the CRC sampler, whose vblank-waiting reads hold the NVIDIA modeset lock and
        stall halmasuit's commits, so the probe or login that follows runs at the driver's own
        speed. A failed stop is noted and the run goes on."""
        result = self.layer.remote(["sudo", "-n", "systemctl", "stop", SAMPLER_UNIT])
        if result.returncode == 0:
            run.say(f"stopped {SAMPLER_UNIT} after the hold")
        else:
            run.say(f"could not stop {SAMPLER_UNIT}: rc {result.returncode}: {result.stderr.strip()}")

    def _hold(self) -> str | None:
        """Hold the lab boot until its greeter event is 30 s old in its journal.

        Returns None once held, or why the 300 second deadline passed first. Each query that
        fails or prints unreadable output counts as not yet, and the last such problem is
        part of the reason.
        """
        greeter: int | None = None
        newest: int | None = None
        problem = ""

        def held() -> bool | None:
            nonlocal greeter, newest, problem
            newest = None
            try:
                if greeter is None:
                    greeter = self._greeter_event_us()
                if greeter is None:
                    return None
                newest = self._newest_entry_us()
            except LabError as err:
                problem = str(err)
                return None
            if newest is not None and newest - greeter >= HOLD_AFTER_GREETER_SECONDS * MICROSECONDS_PER_SECOND:
                return True
            return None

        try:
            self._poll(
                "the greeter event and 30 s of lab boot journal after it",
                held,
                HOLD_DEADLINE_SECONDS,
            )
        except LabError:
            return self._hold_reason(greeter, newest, problem)
        return None

    @staticmethod
    def _hold_reason(greeter: int | None, newest: int | None, problem: str) -> str:
        if greeter is None:
            reason = (
                f"no {HALMASUIT_UNIT} foreground_changed to greeter event in the lab boot journal "
                f"within {HOLD_DEADLINE_SECONDS} seconds"
            )
        elif newest is None:
            reason = "the lab boot journal's newest entry was not readable after the greeter event"
        else:
            past = (newest - greeter) / MICROSECONDS_PER_SECOND
            reason = (
                f"the lab boot's newest journal entry was {past:.1f} s past the greeter event at the "
                f"{HOLD_DEADLINE_SECONDS} second deadline; {HOLD_AFTER_GREETER_SECONDS} s needed"
            )
        if problem:
            reason += f"; last read problem: {problem}"
        return reason

    def _attended_wait(self, run: RunLog, signal: Path) -> str | None:
        """Hold the lab boot for a login at the greeter, then for the operator's return file.

        Returns None once the login is seen and the return file exists, or why the login wait
        ended without a login. After the login it says how to return gnomon, then waits for the
        file with no deadline.
        """
        run.say(
            "greeter is up on gnomon: the person may log in; "
            f"waiting up to {ATTENDED_LOGIN_DEADLINE_SECONDS} seconds for the login"
        )
        reason = self._await_login(signal)
        if reason is not None:
            return reason
        touch = shlex.join(["touch", str(signal)])
        run.say(f"session is up on gnomon; when you are done, return gnomon with: {touch}")
        self._poll("the return file", lambda: True if self._signalled(signal) else None, math.inf)
        return None

    def _await_login(self, signal: Path) -> str | None:
        """Wait for both login events in the lab boot journal, or for the return file first.

        Returns None once both events are there, in either order. Otherwise returns why the wait
        ended: the return file existed before a login, or ATTENDED_LOGIN_DEADLINE_SECONDS passed.
        Each journal query that fails counts as not yet, and the last such failure is part of a
        deadline reason.
        """
        problem = ""

        def logged_in() -> bool | None:
            nonlocal problem
            try:
                if LOGIN_EVENTS <= self._halmasuit_event_names():
                    return True
            except LabError as err:
                problem = str(err)
            return False if self._signalled(signal) else None

        try:
            logged = self._poll("a login at the greeter", logged_in, ATTENDED_LOGIN_DEADLINE_SECONDS)
        except LabError:
            reason = (
                f"no login within {ATTENDED_LOGIN_DEADLINE_SECONDS} seconds: halmasuit.service's lab "
                "boot journal did not hold both session_opened and session_client_first_frame"
            )
            return f"{reason}; last read problem: {problem}" if problem else reason
        return None if logged else "the return file appeared before a login"

    def _signalled(self, signal: Path) -> bool:
        """Whether the operator's return file exists; a check that fails counts as not yet."""
        return self.layer.local(["test", "-e", str(signal)]).returncode == 0

    def _halmasuit_event_names(self) -> set[str]:
        """The event name of every halmasuit Event in the lab boot journal."""
        names: set[str] = set()
        for record in self._halmasuit_records():
            event = _halmasuit_event(record)
            if event is not None and isinstance(event.get("event"), str):
                names.add(event["event"])
        return names

    def _halmasuit_records(self) -> list[dict]:
        """Every entry of halmasuit.service's lab boot journal, oldest first."""
        result = self.layer.remote(
            [
                "sudo",
                "-n",
                "journalctl",
                "-b",
                "0",
                f"_SYSTEMD_UNIT={HALMASUIT_UNIT}",
                "-o",
                "json",
                "--all",
                "--no-pager",
            ]
        )
        return _journal_records(_ok(result, f"read {HALMASUIT_UNIT}'s lab boot journal"))

    def _greeter_event_us(self) -> int | None:
        """Journal monotonic time of the lab boot's first halmasuit greeter event, or None while there is none."""
        for record in self._halmasuit_records():
            if _is_greeter_event(record):
                return _monotonic_us(record)
        return None

    def _newest_entry_us(self) -> int | None:
        """Journal monotonic time of the lab boot's newest entry, or None while the journal is empty."""
        result = self.layer.remote(
            ["sudo", "-n", "journalctl", "-b", "0", "-n", "1", "-o", "json", "--all", "--no-pager"]
        )
        records = _journal_records(_ok(result, "read the lab boot journal's newest entry"))
        return _monotonic_us(records[-1]) if records else None

    def _collect_firmware(self, run: RunLog, *, include_bitmap: bool = True) -> None:
        """Copy each firmware file byte for byte; one that gnomon cannot give is noted and skipped."""
        for remote in FIRMWARE_FILES:
            if not include_bitmap and remote == "/sys/firmware/acpi/bgrt/image":
                continue
            result = self.layer.remote(["sudo", "-n", "base64", "-w0", remote])
            if result.returncode != 0:
                detail = result.stderr.strip() or "no output"
                run.say(f"firmware: {remote} unavailable: {detail}")
                continue
            try:
                # validate=True: a character outside the base64 alphabet is undecodable, not dropped.
                data = base64.b64decode(result.stdout, validate=True)
            except ValueError as err:
                run.say(f"firmware: {remote} unavailable: undecodable base64 output ({err})")
                continue
            destination = run.directory / _firmware_destination(remote)
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(data)

    def _collect_journal(self, run: RunLog, lab_boot: str) -> None:
        """Save the lab boot's journal as journal.json; a lab boot gnomon cannot give is noted, not failed."""
        # journalctl -b takes the undashed id; /proc prints boot ids dashed.
        result = self.layer.remote(
            ["sudo", "-n", "journalctl", "-b", _boot_key(lab_boot), "-o", "json", "--all", "--no-pager"]
        )
        if result.returncode != 0:
            detail = result.stderr.strip() or "no output"
            run.say(
                f"journal: journalctl -b {lab_boot} failed (rc {result.returncode}): {detail}; "
                "journal.json not written"
            )
            return
        (run.directory / "journal.json").write_bytes(result.stdout.encode("utf-8"))

    def _lab_boot_after(self, run: RunLog, before: str, returned: str) -> str | None:
        """The boot list-boots lists right after `before`, or None when the lab boot left no journal."""
        result = self.layer.remote(["sudo", "-n", "journalctl", "--list-boots", "-o", "json", "--no-pager"])
        if result.returncode != 0:
            detail = result.stderr.strip() or "no output"
            run.say(
                f"journal: journalctl --list-boots failed (rc {result.returncode}): {detail}; "
                "journal.json not written"
            )
            return None
        try:
            boots = parse_boot_list(result.stdout)
        except LabError as err:
            run.say(f"journal: {err}; journal.json not written")
            return None
        keys = [_boot_key(boot) for boot in boots]
        if _boot_key(before) not in keys:
            run.say(f"journal: boot {before} from before the run is not listed; journal.json not written")
            return None
        following = keys.index(_boot_key(before)) + 1
        if following == len(boots) or keys[following] == _boot_key(returned):
            run.say("journal: lab boot left no journal; journal.json not written")
            return None
        return boots[following]

    def _abort(self, run: RunLog) -> None:
        run.say("aborting: removing the lab entry and clearing the one-shot")
        for argv in (
            ["sudo", "-n", "rm", "-f", ESP_ENTRY],
            ["sudo", "-n", "bootctl", "set-oneshot", ""],
        ):
            result = self.layer.remote(argv)
            if result.returncode != 0:
                detail = result.stderr.strip() or result.stdout.strip()
                run.say(
                    f"abort step failed: {shlex.join(argv)}: {detail}; "
                    f"{ESP_ENTRY} and the one-shot may need manual cleanup on gnomon"
                )


def main(
    argv: Sequence[str] | None = None,
    *,
    layer: Layer | None = None,
    clock: Clock | None = None,
) -> int:
    parser = argparse.ArgumentParser(
        description="Boot gnomon once per experiment and verify its default is preserved."
    )
    parser.add_argument("experiments", nargs="+", metavar="EXPERIMENT", choices=sorted(EXPERIMENTS))
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument(
        "--staged-desktop", action="store_true",
        help="film the DP-3 handoff, DP-2 activation and dissolve with four-second holds and a sync pulse",
    )
    modes.add_argument(
        "--continuity-desktop", action="store_true",
        help="same retained DP-3 trial with hosted Niri, leave it running until the next reboot",
    )
    modes.add_argument(
        "--continuity", action="store_true",
        help="one-shot firmware dissolve and retained DP-3 takeover on Gnomon, then return",
    )
    modes.add_argument(
        "--matched", action="store_true",
        help="try the advertised 241.5 MHz firmware raster on Gnomon's DP-3, then return",
    )
    modes.add_argument(
        "--gop", action="store_true",
        help="run the camera handoff with a measurement-only UKI stub and omit the BGRT bitmap",
    )
    modes.add_argument(
        "--handoff", action="store_true",
        help="build halmasuit-production on Gnomon with NVIDIA tracing, camera sync and flip timing without CRC sampling",
    )
    modes.add_argument(
        "--desktop", action="store_true",
        help="boot halmasuit-production once, save a boot snapshot and leave the desktop running",
    )
    modes.add_argument(
        "--attended",
        action="store_true",
        help="hold the halmasuit boot for a person to log in at the greeter, then wait for the return file",
    )
    parser.add_argument(
        "--nix-config",
        type=Path,
        default=Path.home() / "nix-config",
        help="nix-config checkout that exposes labSystems",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=REPO_ROOT,
        help="halmasuit checkout whose HEAD is built into the lab images",
    )
    parser.add_argument(
        "--state-root",
        type=Path,
        default=Path.home() / ".local" / "state" / "halmasuit-lab" / "runs",
        help="directory for per-run logs",
    )
    parser.add_argument("--wol-iface", default="enp7s0", help="gnomon interface read for its WoL MAC")
    parser.add_argument(
        "--display-manager", default="display-manager.service", help="unit that must be active after return"
    )
    parser.add_argument(
        "--netconsole-port",
        type=int,
        default=NETCONSOLE_PORT,
        help="UDP port that receives gnomon's netconsole stream",
    )
    parser.add_argument(
        "--probe-user",
        default=DEFAULT_PROBE_USER,
        help="user whose pam_unix authentication failure must appear in the lab boot journal for the probe to pass",
    )
    options = parser.parse_args(argv)
    if options.continuity_desktop or options.staged_desktop:
        options.continuity = options.desktop = True
    if options.continuity and options.experiments != ["halmasuit-production"]:
        parser.error("--continuity requires just halmasuit-production")
    if options.matched and options.experiments != ["halmasuit-production"]:
        parser.error("--matched requires just halmasuit-production")
    if options.gop and options.experiments != ["halmasuit-production"]:
        parser.error("--gop requires just halmasuit-production")
    if options.handoff and options.experiments != ["halmasuit-production"]:
        parser.error("--handoff requires just halmasuit-production")
    if options.desktop and options.experiments != ["halmasuit-production"]:
        parser.error("--desktop requires just halmasuit-production")
    if options.attended and options.experiments != ["halmasuit"]:
        parser.error(ATTENDED_REFUSAL)
    runner = Lab(
        layer or SystemLayer(),
        clock or SystemClock(),
        repo_root=options.repo_root,
        nix_config=options.nix_config,
        state_root=options.state_root,
        wol_iface=options.wol_iface,
        display_manager=options.display_manager,
        netconsole_port=options.netconsole_port,
        probe_user=options.probe_user,
        emit=print,
    )
    for name in options.experiments:
        try:
            runner.run_experiment(
                name, attended=options.attended, handoff=options.handoff, desktop=options.desktop,
                gop=options.gop, matched=options.matched, continuity=options.continuity, staged=options.staged_desktop
            )
        except LabError as err:
            print(f"lab-run: {name} failed: {err}; queue stopped", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
