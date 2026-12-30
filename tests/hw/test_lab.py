#!/usr/bin/env python3
"""Selftest for tests/hw/lab.py.

The runner drives a simulated gnomon through the Layer seam. The simulator
accepts only the command shapes written here and raises UnscriptedCommand on
anything else, so no ssh, nix, sbctl, or network call can reach a real host.
Polling deadlines elapse on FakeClock, so nothing sleeps.

The shapes follow the real tools: `nix build --eval-store auto --store ssh-ng://gnomon`
realises config.system.build.uki in gnomon's store and prints a directory
holding one .efi image that only gnomon can list; `sbctl sign -o OUT IN` signs with
sbctl's own db key; `bootctl list --json=short` marks the entry the loader
boots next with isDefault, a one-shot entry included; `bootctl set-oneshot ""`
clears the one-shot. `nix build` out paths are the fake's `/nix/store/aaaa-EXP-KIND`,
and `sudo -n ln -sfnT TARGET LINK` points a GC root at a build out path, replacing
any link already there; it fails while the GC root directory is missing.
Boot ids are dashed UUIDs as /proc/sys/kernel/random/boot_id prints them;
`journalctl --list-boots -o json` prints them without dashes; `journalctl -b ID -o json` takes
only the undashed form (a dashed id fails with "Failed to add match 'ID': Invalid argument") and
fails with "Data from the specified boot (ID) is not available" for a boot with no journal.
"""

import base64
import contextlib
import io
import itertools
import json
import re
import socket
import tempfile
import threading
import unittest
import uuid
from collections.abc import Callable, Mapping, Sequence
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import NamedTuple

import lab

NIX_CONFIG = "/nonexistent/nix-config"
REPO = "/nonexistent/halmasuit"
REV = "c" * 40
MAC = "02:00:00:0a:0b:0c"
OLD = "nixos-generation-6.efi"
PRUNED = "nixos-generation-5.efi"
DEFAULT = "nixos-generation-7.efi"
LAB = "halmasuit-lab.efi"
ESP = "/boot/EFI/Linux/halmasuit-lab.efi"
STAGED_DIR = "/var/lib/halmasuit-lab"
STAGED = "/var/lib/halmasuit-lab/halmasuit-lab.efi"
UKI_IMAGE_NAME = "lab-uki.efi"
BOOT_ID = "/proc/sys/kernel/random/boot_id"
SELECTED = (
    "sudo",
    "-n",
    "sh",
    "-c",
    "tail -c +5 /sys/firmware/efi/efivars/LoaderEntrySelected-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
    " | iconv -f UTF-16LE -t UTF-8",
)
MIB = 1024 * 1024
GIB = 1024 * MIB
UKI_BYTES = 60 * MIB
INSTALLABLE = re.compile(
    r"(?P<nix>.+)#labSystems\.gnomon\.(?P<exp>[a-z-]+)\.config\.system\.build\.(?P<kind>toplevel|uki)"
)
BUILD_PREFIX = (
    "nix",
    "build",
    "--eval-store",
    "auto",
    "--store",
    "ssh-ng://gnomon",
    "--no-link",
    "--print-out-paths",
)
UKI_DIR = re.compile(r"/nix/store/aaaa-(?P<exp>[a-z-]+)-uki")
UKI_IMAGE = re.compile(r"/nix/store/aaaa-(?P<exp>[a-z-]+)-uki/" + re.escape(UKI_IMAGE_NAME))
PROC_DIR = re.compile(r"/proc/(?P<pid>\d+)")
# The PAM service each experiment's lab image authenticates through: the greeter's own service.
IMAGE_PAM_SERVICE = {
    "baseline": "greetd",
    "halmasuit": "halmasuit",
    "halmasuit-production": "halmasuit",
}
GC_ROOT_DIR = "/nix/var/nix/gcroots/halmasuit-lab"
GC_LINKS = {
    "toplevel": f"{GC_ROOT_DIR}/toplevel",
    "uki": f"{GC_ROOT_DIR}/uki",
}
TOPLEVEL_OUT = re.compile(r"/nix/store/aaaa-[a-z-]+-toplevel")
GC_TARGETS = {"toplevel": TOPLEVEL_OUT, "uki": UKI_DIR}
LOADER_GUID = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
# Remote path -> run-directory destination (frozen run layout E1-D6).
FIRMWARE_LAYOUT = {
    f"/sys/firmware/{name}": f"firmware/{name}"
    for name in (
        "acpi/tables/FPDT",
        "acpi/fpdt/boot/firmware_start_ns",
        "acpi/fpdt/boot/bootloader_load_ns",
        "acpi/fpdt/boot/bootloader_launch_ns",
        "acpi/fpdt/boot/exitbootservice_start_ns",
        "acpi/fpdt/boot/exitbootservice_end_ns",
        "acpi/bgrt/status",
        "acpi/bgrt/type",
        "acpi/bgrt/version",
        "acpi/bgrt/xoffset",
        "acpi/bgrt/yoffset",
        "acpi/bgrt/image",
        f"efi/efivars/LoaderTimeInitUSec-{LOADER_GUID}",
        f"efi/efivars/LoaderTimeExecUSec-{LOADER_GUID}",
        f"efi/efivars/LoaderFirmwareInfo-{LOADER_GUID}",
    )
}
FIRMWARE_LAYOUT["/sys/kernel/boot_params/data"] = "firmware/boot_params/data"
PROBE_UNIT = "lab-probe.service"
PROBE_USER = "joshsymonds"
# The retry policy the probe must hold: starts, the wait after each start, and the deadline from the first start.
PROBE_MAX_STARTS = 5
PROBE_WAIT_SECONDS = 30
PROBE_DEADLINE_SECONDS = 180
PROBE_JOURNAL = ("sudo", "-n", "journalctl", "-b", "0", "-o", "cat", "--no-pager", "SYSLOG_FACILITY=10")
HALMASUIT_UNIT = "halmasuit.service"
GREETER_EVENT = {"event": "foreground_changed", "to": "greeter"}
# The hold's two queries of the lab boot's journal, and the return reboot.
HOLD_GREETER = (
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
)
HOLD_NEWEST = ("sudo", "-n", "journalctl", "-b", "0", "-n", "1", "-o", "json", "--all", "--no-pager")
REBOOT = ("sudo", "-n", "systemctl", "reboot")
HOLD_DEADLINE_SECONDS = 300
PROBE_START = ("sudo", "-n", "systemctl", "start", PROBE_UNIT)
SAMPLER_STOP = ("sudo", "-n", "systemctl", "stop", "lab-crc.service")
GREETER_PID = 1459
GREETER_SETTLE_SECONDS = 10
# The greeter event lands at 10 s; the hold passes 30 s later at 40 s; the probe waits 10 s more for its greeter check.
HALMASUIT_RETURN_SECONDS = 50
SPAWNED = {"event": "greeter_spawned", "pid": GREETER_PID}
DIED_PRE_AUTH = {"event": "greeter_died_pre_auth", "pid": GREETER_PID}
TERMINATED = {"event": "greeter_terminated", "pid": GREETER_PID}
# The attended run: the two login events, the operator's return file, the login wait's deadline,
# the refusal --attended gives for other experiment lists, and the clock cap for an untouched file.
SESSION_OPENED = {"event": "session_opened"}
SESSION_FIRST_FRAME = {"event": "session_client_first_frame"}
RETURN_FILE = "return"
ATTENDED_LOGIN_SECONDS = 1800
ATTENDED_REFUSAL = "--attended needs exactly the halmasuit experiment"
RUN_CAP_SECONDS = 10_000
JOURNAL_EPOCH_US = 1792656320120487
KERNEL_LINE = {"_TRANSPORT": "kernel", "PRIORITY": "6", "MESSAGE": "kernel line"}
PAM_DIR = "/etc/pam.d/"
NIX_PAM_LIB = "/nix/store/0k8sd0c3i0lb8z3zqd1q3n1j9bq5vxk2-linux-pam-1.7.2/lib/security"
# NixOS shapes: greetd delegates its auth to login through a substack.
GREETD_PAM = "# Autogenerated by NixOS\nauth substack login\naccount include login\nsession include login\n"
LOGIN_PAM = (
    f"auth sufficient {NIX_PAM_LIB}/pam_unix.so likeauth try_first_pass # unix (order 11700)\n"
    f"auth required {NIX_PAM_LIB}/pam_deny.so # deny (order 12000)\n"
    f"account required {NIX_PAM_LIB}/pam_unix.so # unix\n"
    f"session required {NIX_PAM_LIB}/pam_unix.so # unix\n"
    f"password sufficient {NIX_PAM_LIB}/pam_unix.so nullok # unix (order 10200)\n"
)
# A login stack whose two pam_unix auth lines carry nullok, so they accept a blank password.
UNIX_EARLY_NULLOK = f"auth optional {NIX_PAM_LIB}/pam_unix.so likeauth nullok # unix-early (order 11700)"
UNIX_NULLOK = f"auth sufficient {NIX_PAM_LIB}/pam_unix.so likeauth nullok try_first_pass # unix (order 13100)"
LOGIN_PAM_NULLOK_AUTH = (
    f"{UNIX_EARLY_NULLOK}\n"
    f"{UNIX_NULLOK}\n"
    f"auth required {NIX_PAM_LIB}/pam_deny.so # deny (order 12000)\n"
    f"account required {NIX_PAM_LIB}/pam_unix.so # unix\n"
    f"session required {NIX_PAM_LIB}/pam_unix.so # unix\n"
    f"password sufficient {NIX_PAM_LIB}/pam_unix.so nullok # unix (order 10200)\n"
)
NIXOS_PAM = {"greetd": GREETD_PAM, "login": LOGIN_PAM}
# NixOS's security.pam.services.halmasuit = {} is a full stack shaped like LOGIN_PAM.
HALMASUIT_PAM = {"halmasuit": LOGIN_PAM}
# A service that includes login through a substack, whose target the caller may leave out.
HALMASUIT_SUBSTACK = "auth substack login\naccount include login\nsession include login\n"


def lockout_line(module: str) -> str:
    return f"auth required {NIX_PAM_LIB}/{module}.so preauth # lockout (order 10000)\n"


def probe_line(user: str, service: str = "greetd") -> str:
    """The authpriv line pam_unix writes for a wrong password typed at the service's greeter."""
    return (
        f"pam_unix({service}:auth): authentication failure; logname= uid=0 euid=0 tty= "
        f"ruser= rhost=  user={user}"
    )


def tracing_fields(inner: str, unit: str = HALMASUIT_UNIT) -> dict[str, str]:
    """The journal fields of a halmasuit tracing-JSON line whose fields.json holds `inner`."""
    message = {
        "timestamp": "2026-10-22T12:00:10.000000Z",
        "level": "INFO",
        "fields": {"json": inner},
        "target": "halmasuit::event",
    }
    return {
        "_TRANSPORT": "stdout",
        "SYSLOG_IDENTIFIER": "halmasuit",
        "_SYSTEMD_UNIT": unit,
        "PRIORITY": "6",
        "MESSAGE": json.dumps(message, separators=(",", ":")),
    }


GREETER_FIELDS = tracing_fields(json.dumps(GREETER_EVENT, separators=(",", ":")))


def journal_entry(boot: str, at: float, fields: Mapping[str, str]) -> dict[str, str]:
    """One `journalctl -o json` record stamped `at` seconds after the boot starts; every value is a string."""
    micros = round(at * 1_000_000)
    return {
        "__REALTIME_TIMESTAMP": str(JOURNAL_EPOCH_US + micros),
        "__MONOTONIC_TIMESTAMP": str(micros),
        "_BOOT_ID": boot,
        "_HOSTNAME": "gnomon",
        **fields,
    }


def journal_text(records: Sequence[Mapping[str, str]]) -> str:
    """`journalctl -o json` output: one compact object per line."""
    return "".join(json.dumps(record, separators=(",", ":")) + "\n" for record in records)


def firmware_fixtures() -> dict[str, bytes]:
    """Each firmware file's bytes in the shape the kernel serves it.

    sysfs files are decimal text with a trailing newline; efivarfs files start with a
    4-byte attributes word, and systemd-boot's variables hold NUL-terminated UTF-16LE text
    (LoaderTime* a decimal microsecond count, LoaderFirmwareInfo the firmware vendor);
    FPDT, BGRT image and boot_params are binary and include bytes that text mode would mangle.
    """
    binary = bytes(range(256)) + b"\r\n\x00\xff"
    attributes = b"\x06\x00\x00\x00"
    return {
        "/sys/firmware/acpi/tables/FPDT": b"FPDT" + binary,
        "/sys/firmware/acpi/fpdt/boot/firmware_start_ns": b"1004000\n",
        "/sys/firmware/acpi/fpdt/boot/bootloader_load_ns": b"2008000\n",
        "/sys/firmware/acpi/fpdt/boot/bootloader_launch_ns": b"3012000\n",
        "/sys/firmware/acpi/fpdt/boot/exitbootservice_start_ns": b"4016000\n",
        "/sys/firmware/acpi/fpdt/boot/exitbootservice_end_ns": b"5020000\n",
        "/sys/firmware/acpi/bgrt/status": b"1\n",
        "/sys/firmware/acpi/bgrt/type": b"0\n",
        "/sys/firmware/acpi/bgrt/version": b"1\n",
        "/sys/firmware/acpi/bgrt/xoffset": b"312\n",
        "/sys/firmware/acpi/bgrt/yoffset": b"184\n",
        "/sys/firmware/acpi/bgrt/image": b"BM" + binary,
        "/sys/kernel/boot_params/data": binary * 4,
        f"/sys/firmware/efi/efivars/LoaderTimeInitUSec-{LOADER_GUID}": attributes
        + "1234567\x00".encode("utf-16-le"),
        f"/sys/firmware/efi/efivars/LoaderTimeExecUSec-{LOADER_GUID}": attributes
        + "2345678\x00".encode("utf-16-le"),
        f"/sys/firmware/efi/efivars/LoaderFirmwareInfo-{LOADER_GUID}": attributes
        + "EDK II 1.00\x00".encode("utf-16-le"),
    }


class UnscriptedCommand(AssertionError):
    """A command reached the simulator that no scripted shape accepts."""


RECEIVED = datetime(2026, 10, 21, 12, 0, 0, 123456, tzinfo=timezone.utc)
RECEIVED_STAMP = "2026-10-21T12:00:00.123456+00:00"


def _ok(stdout: str = "") -> lab.Result:
    return lab.Result(0, stdout, "")


def boot_uuid(label: str) -> str:
    """A dashed, lowercase UUID shaped like /proc/sys/kernel/random/boot_id, stable per label."""
    return str(uuid.uuid5(uuid.NAMESPACE_URL, f"halmasuit-test-boot:{label}"))


def journal_of(boot: str) -> str:
    """A boot's `journalctl -o json` output: one compact object per line, carrying the boot's undashed id."""
    undashed = boot.replace("-", "")
    records = [
        {"__REALTIME_TIMESTAMP": "1000001", "_BOOT_ID": undashed, "MESSAGE": f"kernel line for {boot}"},
        {"__REALTIME_TIMESTAMP": "1000002", "_BOOT_ID": undashed, "MESSAGE": "unicode é survives"},
    ]
    return "".join(json.dumps(record, separators=(",", ":")) + "\n" for record in records)


def bootctl_json(ids: Sequence[str], defaults: Sequence[str], reported: Sequence[str] = ()) -> str:
    """`bootctl list --json=short` output: one object per entry, isDefault marks the default.

    As on a real host, entries the boot loader reported at the current boot
    (LoaderEntries) but that are gone from the ESP appear as `loader` records,
    and the loader's built-in reboot-to-firmware entry appears as `auto`.
    """
    records = [
        {
            "type": "type2",
            "source": "esp",
            "id": entry,
            "path": f"/boot/EFI/Linux/{entry}",
            "title": "NixOS Generation",
            "isReported": entry in reported,
            "isDefault": entry in defaults,
            "isSelected": False,
        }
        for entry in ids
    ]
    records += [
        {
            "type": "loader",
            "source": "esp",
            "id": entry,
            "isReported": True,
            "isDefault": False,
            "isSelected": False,
        }
        for entry in sorted(set(reported) - set(ids))
    ]
    records.append(
        {
            "type": "auto",
            "source": "esp",
            "id": "auto-reboot-to-firmware-setup",
            "title": "Reboot Into Firmware Interface",
            "isReported": True,
            "isDefault": False,
            "isSelected": False,
        }
    )
    return json.dumps(records, indent=2)


class FakeClock:
    def __init__(self) -> None:
        self.now = 0.0

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds

    def stamp(self) -> str:
        return "20260101T000000Z"


class FakeNetconsole:
    """The listener the fake layer hands out. Datagrams reach it only while it is open."""

    def __init__(self, trace: list[str], on_datagram: Callable[[datetime, bytes], None]) -> None:
        self.trace = trace
        self.on_datagram = on_datagram
        self.open = True

    def deliver(self, datagram: bytes) -> None:
        self.on_datagram(RECEIVED, datagram)

    def stop(self) -> None:
        self.open = False
        self.trace.append("listen:stop")


class ProbeStart(NamedTuple):
    """One `systemctl start` of lab-probe.service: the authpriv lines it writes, its exit status, and how long it blocks."""

    lines: tuple[str, ...] = ()
    rc: int = 0
    seconds: float = 0.0


class FakeGnomon:
    """Simulated gnomon behind the Layer seam.

    lab_mode is what the lab image does when it boots: "boots" comes up as the
    lab, "returns" fails and falls back to the default, "poweroff" powers off.
    The machine is up with boot-1 running the default entry at the start.

    bootctl names the one-shot as the default whenever a one-shot is set, as
    the real tool does. install_moves_default makes the default change as soon
    as the lab entry lands in the ESP, before any one-shot is set.
    """

    def __init__(
        self,
        *,
        lab_mode: str = "boots",
        sessions: Sequence[tuple[str, str, str]] = (),
        esp_free: int = GIB,
        login_on_lab_boot: Sequence[tuple[str, str, str]] | None = None,
        install_moves_default: bool = False,
        return_adds_generation: bool = False,
        display_manager: str = "active",
        uki_files: Sequence[str] = (UKI_IMAGE_NAME,),
        gc_roots: Mapping[str, str] | None = None,
        fail_gc_root: str | None = None,
        bind_fails: bool = False,
        deliveries: Mapping[str, Sequence[bytes]] | None = None,
        firmware: Mapping[str, bytes] | None = None,
        firmware_garbled: Sequence[str] = (),
        lab_journal: bool = True,
        list_boots_fails: bool = False,
        pam_files: Mapping[str, str] | None = None,
        lab_pam_files: Mapping[str, str] | None = None,
        probe_log: Sequence[str] | None = None,
        probe_rc: int = 0,
        probe_script: Sequence[ProbeStart] | None = None,
        greeter_event_at: float | None = None,
        lab_journal_ends_at: float | None = None,
        lab_journal_extra: Sequence[tuple[float, Mapping[str, str]]] = (),
        hold_query_failures: int = 0,
        live_pids: Sequence[int] = (),
        proc_error: str | None = None,
        probe_query_fails: bool = False,
        return_file_at: float | None = None,
        journal_outage: tuple[float, float] | None = None,
        sampler_stop_rc: int = 0,
    ) -> None:
        self.sampler_stop_rc = sampler_stop_rc
        self.lab_mode = lab_mode
        self.sessions = list(sessions)
        self.esp_free = esp_free
        self.login_on_lab_boot = None if login_on_lab_boot is None else list(login_on_lab_boot)
        self.install_moves_default = install_moves_default
        self.return_adds_generation = return_adds_generation
        self.display_manager = display_manager
        self.uki_files = list(uki_files)
        self.calls: list[tuple[str, tuple[str, ...]]] = []
        self.events: list[str] = []
        self.woken: list[str] = []
        self.up = True
        self.pending = False
        self.powered_off = False
        self.boots = 1
        self.current_boot = boot_uuid("boot-1")
        # persisted maps each boot with a journal to its `journalctl -o json` text, oldest first.
        # Two boots from before the run are already on disk, as on a machine that has run for a while.
        self.persisted: dict[str, str] = {
            boot_uuid("older-1"): journal_of(boot_uuid("older-1")),
            boot_uuid("older-2"): journal_of(boot_uuid("older-2")),
            self.current_boot: journal_of(self.current_boot),
        }
        # lab_journal False models the initramfs-only lab boot, which never persists a journal.
        self.lab_journal = lab_journal
        self.list_boots_fails = list_boots_fails
        self.lab_boot: str | None = None
        self.selected = DEFAULT
        self.default = DEFAULT
        self.esp = {DEFAULT, OLD}
        # LoaderEntries of the running boot: what the loader found on the ESP
        # when it started. PRUNED was reported at boot-1 and is gone since.
        self.reported = {DEFAULT, OLD, PRUNED}
        self.oneshot: str | None = None
        self.staged = False
        self.profiles = ["system-6-link", "system-7-link"]
        # gc_roots models links an earlier run left behind, so the directory exists
        # with them. fail_gc_root names the GC root whose `ln` is refused.
        self.gc_dir = gc_roots is not None
        self.gc_roots: dict[str, str] = dict(gc_roots or {})
        self.fail_gc_root = fail_gc_root
        # trace interleaves gnomon events, emitted lines, and listener start/stop in order.
        self.trace: list[str] = []
        self.bind_fails = bind_fails
        # deliveries maps an event to the datagrams the netconsole stream sends right after it.
        self.deliveries = dict(deliveries or {})
        self.netconsole_ports: list[int] = []
        self.listener: FakeNetconsole | None = None
        # firmware maps a path to the bytes gnomon serves; a path not in it is absent.
        # firmware_garbled names paths whose base64 output is not valid base64.
        self.firmware = dict(firmware or {})
        self.firmware_garbled = tuple(firmware_garbled)
        # pam_files is the /etc/pam.d tree the default entry's boot holds; lab_pam_files is the tree the
        # lab entry's boot holds, since the lab image has its own toplevel. A name not in a tree is missing.
        self.pam_files = dict(pam_files or NIXOS_PAM)
        self.lab_pam_files = dict(lab_pam_files or {**NIXOS_PAM, **HALMASUIT_PAM})
        # probe_script gives each start of lab-probe.service in turn. Without it, every start writes
        # probe_log (default: the probe user's line for the lab image's PAM service) and returns probe_rc.
        self.probe_script = None if probe_script is None else list(probe_script)
        self.probe_log = None if probe_log is None else list(probe_log)
        self.probe_rc = probe_rc
        self.lab_exp = ""
        self.live_pids = set(live_pids)
        self.proc_error = proc_error
        self.probe_query_fails = probe_query_fails
        self.clock = FakeClock()
        self.probe_starts: list[str] = []
        self.probe_start_times: list[float] = []
        self.probe_query_times: list[float] = []
        # authpriv maps a boot id to the SYSLOG_FACILITY=10 lines that boot's journal holds.
        self.authpriv: dict[str, list[str]] = {}
        # greeter_event_at is when halmasuit logs the greeter event, in seconds after the lab boot starts.
        # lab_journal_ends_at is when the lab boot's journal stops growing; None keeps it growing.
        # lab_journal_extra holds (seconds after the lab boot starts, entry fields) for other entries.
        # hold_query_failures makes that many hold queries fail the way an unreachable gnomon does.
        self.greeter_event_at = greeter_event_at
        self.lab_journal_ends_at = lab_journal_ends_at
        self.lab_journal_extra = list(lab_journal_extra)
        self.hold_query_failures = hold_query_failures
        self.lab_started_at = 0.0
        self.reboot_clock: list[float] = []
        # return_file_at is when the operator touches the attended run's return file; None never
        # does. journal_outage is the clock window in which halmasuit's journal queries fail, as
        # an unreachable gnomon fails them.
        self.return_file_at = return_file_at
        self.journal_outage = journal_outage
        self.return_checks: list[str] = []

    def say(self, message: str) -> None:
        self.trace.append(f"say:{message}")

    def netconsole(self, port: int, on_datagram: Callable[[datetime, bytes], None]) -> FakeNetconsole:
        if self.bind_fails:
            raise lab.LabError(f"cannot listen for netconsole on UDP port {port}: Address already in use")
        self.netconsole_ports.append(port)
        self.trace.append("listen:start")
        self.listener = FakeNetconsole(self.trace, on_datagram)
        return self.listener

    def _event(self, event: str) -> None:
        self.events.append(event)
        self.trace.append(event)
        if self.listener is not None and self.listener.open:
            for datagram in self.deliveries.get(event, ()):
                self.listener.deliver(datagram)

    def _boot(self) -> None:
        self.boots += 1
        self.current_boot = boot_uuid(f"boot-{self.boots}")
        self.reported = set(self.esp)
        choice = self.oneshot or self.default
        self.oneshot = None
        if choice == LAB:
            self.lab_boot = self.current_boot
            self.lab_started_at = self.clock.now
        if choice != LAB or self.lab_journal:
            self.persisted[self.current_boot] = journal_of(self.current_boot)
        if choice != LAB:
            self.selected = choice
            self.up = True
            if self.return_adds_generation:
                newest = max(int(name.split("-")[1]) for name in self.profiles)
                self.profiles.append(f"system-{newest + 1}-link")
            return
        self.selected = LAB
        if self.login_on_lab_boot is not None:
            self.sessions = list(self.login_on_lab_boot)
        self.up = self.lab_mode == "boots"
        self.pending = self.lab_mode == "returns"
        self.powered_off = self.lab_mode == "poweroff"

    def _is_up(self) -> bool:
        if not self.up and self.pending:
            self.pending = False
            self._boot()
        return self.up

    def _listing(self) -> str:
        if self.oneshot is not None and self.oneshot in self.esp:
            default = self.oneshot
        elif self.install_moves_default and LAB in self.esp:
            default = LAB
        else:
            default = self.default
        return bootctl_json(sorted(self.esp), [default], sorted(self.reported))

    def local(self, argv: Sequence[str]) -> lab.Result:
        command = tuple(argv)
        self.calls.append(("local", command))
        if command == ("git", "-C", REPO, "rev-parse", "HEAD"):
            return _ok(f"{REV}\n")
        if command == ("git", "-C", REPO, "show", f"{REV}:tests/lib/desktop.patch"):
            return _ok("desktop patch from HEAD\n")
        handoff = ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV)
        if command in (handoff, (*handoff, "--desktop"), (*handoff, "--gop"), (*handoff, "--matched"),
                       (*handoff, "--continuity"), (*handoff, "--continuity-desktop"), (*handoff, "--staged-desktop")):
            revision = "d" * 40 + "\n" if command[-1] in ("--desktop", "--continuity-desktop", "--staged-desktop") else ""
            return _ok(revision + "/nix/store/aaaa-halmasuit-production-toplevel\n/nix/store/aaaa-halmasuit-production-uki\n")
        if len(command) == 3 and command[:2] == ("test", "-e") and Path(command[2]).is_absolute():
            if Path(command[2]).name == RETURN_FILE:
                return self._return_file(command[2])
        if len(command) == 12 and command[:8] == BUILD_PREFIX:
            match = INSTALLABLE.fullmatch(command[8])
            if (
                match is None
                or match["nix"] != NIX_CONFIG
                or command[9:] != ("--override-input", "halmasuit", f"git+file://{REPO}?rev={REV}")
            ):
                raise UnscriptedCommand(command)
            self._event(f"build:{match['exp']}:{match['kind']}")
            return _ok(f"/nix/store/aaaa-{match['exp']}-{match['kind']}\n")
        raise UnscriptedCommand(command)

    def remote(self, argv: Sequence[str]) -> lab.Result:
        command = tuple(argv)
        self.calls.append(("remote", command))
        if not self._is_up():
            return lab.Result(255, "", "ssh: connect to host gnomon: no route to host")
        return self._gnomon(command)

    def _gnomon(self, argv: tuple[str, ...]) -> lab.Result:
        if argv == ("cat", BOOT_ID):
            return _ok(f"{self.current_boot}\n")
        if argv == ("readlink", "/run/current-system") and self.selected == LAB:
            return _ok(f"/nix/store/aaaa-{self.lab_exp}-toplevel\n")
        if argv == ("loginctl", "list-sessions", "--no-legend"):
            return _ok("".join(f"{sid} 1000 josh - -\n" for sid, _, _ in self.sessions))
        if (
            len(argv) == 7
            and argv[:2] == ("loginctl", "show-session")
            and argv[3:] == ("-p", "Class", "-p", "Type")
        ):
            for sid, cls, typ in self.sessions:
                if sid == argv[2]:
                    return _ok(f"Class={cls}\nType={typ}\n")
            return lab.Result(1, "", "no such session")
        if argv == ("sudo", "-n", "rm", "-f", ESP):
            self.esp.discard(LAB)
            self._event("rm-entry")
            return _ok()
        if argv == ("sudo", "-n", "install", "-d", "-m", "0755", GC_ROOT_DIR):
            self.gc_dir = True
            return _ok()
        if len(argv) == 6 and argv[:4] == ("sudo", "-n", "ln", "-sfnT") and argv[5] in GC_LINKS.values():
            return self._link_root(argv)
        if argv == ("sudo", "-n", "install", "-d", "-m", "0700", STAGED_DIR):
            return _ok()
        if (
            len(argv) == 7
            and argv[:4] == ("sudo", "-n", "sbctl", "sign")
            and argv[4:6] == ("-o", STAGED)
            and UKI_IMAGE.fullmatch(argv[6])
        ):
            self.lab_exp = UKI_IMAGE.fullmatch(argv[6])["exp"]
            self.staged = True
            self._event("stage")
            return _ok()
        if argv == ("df", "-B1", "--output=avail", "/boot"):
            return _ok(f"     Avail\n{self.esp_free}\n")
        if len(argv) == 4 and argv[:3] == ("stat", "-c", "%s") and UKI_IMAGE.fullmatch(argv[3]):
            return _ok(f"{UKI_BYTES}\n")
        if argv == ("sudo", "-n", "bootctl", "list", "--json=short"):
            return _ok(self._listing())
        if len(argv) == 3 and argv[:2] == ("ls", "-1") and UKI_DIR.fullmatch(argv[2]):
            return _ok("".join(f"{name}\n" for name in self.uki_files))
        if argv == ("ls", "-1", "/nix/var/nix/profiles"):
            return _ok("".join(f"{name}\n" for name in self.profiles))
        if argv == ("sudo", "-n", "cp", STAGED, ESP):
            if not self.staged:
                return lab.Result(1, "", "cp: cannot stat staged image")
            self.esp.add(LAB)
            self._event("install")
            return _ok()
        if argv == ("sudo", "-n", "bootctl", "set-oneshot", LAB):
            self.oneshot = LAB
            self._event(f"oneshot:{LAB}")
            return _ok()
        if argv == ("sudo", "-n", "bootctl", "set-oneshot", ""):
            self.oneshot = None
            self._event("oneshot-clear")
            return _ok()
        if argv == REBOOT:
            self._event("reboot")
            self.reboot_clock.append(self.clock.now)
            # The lab boot's journal stops at the reboot that ends it.
            if self.current_boot == self.lab_boot and self.lab_journal:
                self.persisted[self.current_boot] = journal_text(self._lab_journal())
            self.up = False
            self.pending = True
            return _ok()
        if argv == ("cat", "/sys/class/net/enp7s0/address"):
            return _ok(f"{MAC}\n")
        if argv == ("systemctl", "is-active", "display-manager.service"):
            if self.display_manager == "active":
                return _ok("active\n")
            return lab.Result(3, "inactive\n", "")
        if argv == SELECTED:
            return _ok(f"{self.selected}\x00\n")
        if len(argv) == 5 and argv[:4] == ("sudo", "-n", "base64", "-w0") and argv[4] in FIRMWARE_LAYOUT:
            return self._base64(argv[4])
        if argv == ("sudo", "-n", "journalctl", "--list-boots", "-o", "json", "--no-pager"):
            return self._list_boots()
        if len(argv) == 9 and argv[:4] == ("sudo", "-n", "journalctl", "-b") and argv[5:] == (
            "-o",
            "json",
            "--all",
            "--no-pager",
        ):
            return self._read_journal(argv[4])
        if argv == ("sudo", "-n", "systemctl", "start", PROBE_UNIT):
            return self._start_probe()
        if argv == SAMPLER_STOP:
            self._event("sampler-stop")
            if self.sampler_stop_rc:
                return lab.Result(self.sampler_stop_rc, "", "Failed to stop lab-crc.service: Access denied")
            return _ok()
        if argv == PROBE_JOURNAL:
            return _ok("".join(f"{line}\n" for line in self.authpriv.get(self.current_boot, [])))
        if argv in (HOLD_GREETER, HOLD_NEWEST):
            return self._hold_query(argv)
        if len(argv) == 3 and argv[:2] == ("test", "-d") and PROC_DIR.fullmatch(argv[2]):
            return self._proc(int(PROC_DIR.fullmatch(argv[2])["pid"]))
        if len(argv) == 2 and argv[0] == "cat" and argv[1].startswith(PAM_DIR):
            return self._read_pam(argv[1].removeprefix(PAM_DIR))
        raise UnscriptedCommand(argv)

    def _lab_journal(self) -> list[dict[str, str]]:
        """The lab boot's journal so far, oldest first, in `journalctl -o json` shape.

        The kernel writes one line a second from the lab boot's start, the scripted entries
        join them, and nothing is written after lab_journal_ends_at. Journal monotonic time is
        the microseconds since the lab boot started, on the FakeClock.
        """
        elapsed = self.clock.now - self.lab_started_at
        end = elapsed if self.lab_journal_ends_at is None else min(elapsed, self.lab_journal_ends_at)
        stamped: list[tuple[float, Mapping[str, str]]] = [
            (float(second), KERNEL_LINE) for second in range(int(end) + 1)
        ]
        if end != int(end):
            stamped.append((end, KERNEL_LINE))
        if self.greeter_event_at is not None:
            stamped.append((self.greeter_event_at, GREETER_FIELDS))
        stamped.extend(self.lab_journal_extra)
        ordered = sorted(
            ((at, fields) for at, fields in stamped if at <= end), key=lambda item: item[0]
        )
        boot = self.current_boot.replace("-", "")
        return [journal_entry(boot, at, fields) for at, fields in ordered]

    def _hold_query(self, argv: tuple[str, ...]) -> lab.Result:
        """`journalctl -b 0` on the lab boot; the greeter query filters on the unit, the newest takes the last entry."""
        if self.current_boot != self.lab_boot:
            raise UnscriptedCommand(argv)
        if argv == HOLD_GREETER and self.probe_starts:
            self.probe_query_times.append(self.clock.now)
            if self.probe_query_fails:
                return lab.Result(255, "", "ssh: connect to host gnomon port 22: Connection reset by peer")
        if self._in_journal_outage():
            return lab.Result(255, "", "ssh: connect to host gnomon port 22: No route to host")
        if self.hold_query_failures:
            self.hold_query_failures -= 1
            return lab.Result(255, "", "ssh: connect to host gnomon port 22: No route to host")
        records = self._lab_journal()
        if argv == HOLD_GREETER:
            records = [record for record in records if record.get("_SYSTEMD_UNIT") == HALMASUIT_UNIT]
        else:
            records = records[-1:]
        return _ok(journal_text(records))

    def _in_journal_outage(self) -> bool:
        if self.journal_outage is None:
            return False
        start, end = self.journal_outage
        return start <= self.clock.now < end

    def _return_file(self, path: str) -> lab.Result:
        """GNU `test -e` on the attended run's return file: 0 from return_file_at on, 1 before.

        A wait for a file that never appears polls forever on the FakeClock, so past
        RUN_CAP_SECONDS the fake refuses the check.
        """
        if self.clock.now > RUN_CAP_SECONDS:
            raise UnscriptedCommand(f"return file still awaited at {self.clock.now} s: {path}")
        self.return_checks.append(path)
        if self.return_file_at is not None and self.clock.now >= self.return_file_at:
            return _ok()
        return lab.Result(1, "", "")

    def _scripted_start(self, index: int) -> ProbeStart:
        if self.probe_script is not None:
            if index >= len(self.probe_script):
                raise UnscriptedCommand(PROBE_START)
            return self.probe_script[index]
        if index >= PROBE_MAX_STARTS:
            raise UnscriptedCommand(PROBE_START)
        service = IMAGE_PAM_SERVICE[self.lab_exp]
        lines = self.probe_log if self.probe_log is not None else [probe_line(PROBE_USER, service)]
        return ProbeStart(tuple(lines), self.probe_rc)

    def _start_probe(self) -> lab.Result:
        """`systemctl start` on a oneshot: blocks for the start's duration, then returns nonzero when it failed."""
        start = self._scripted_start(len(self.probe_starts))
        self.probe_starts.append(self.current_boot)
        self.probe_start_times.append(self.clock.now)
        self.trace.append("probe:start")
        self.authpriv.setdefault(self.current_boot, []).extend(start.lines)
        self.clock.sleep(start.seconds)
        if start.rc != 0:
            return lab.Result(start.rc, "", f"Job for {PROBE_UNIT} failed")
        return _ok()

    def _proc(self, pid: int) -> lab.Result:
        """GNU `test -d /proc/PID`: 0 while the process exists, 1 once it is gone; a dropped ssh exits 255."""
        if self.proc_error is not None:
            return lab.Result(255, "", self.proc_error)
        return _ok() if pid in self.live_pids else lab.Result(1, "", "")

    def _read_pam(self, name: str) -> lab.Result:
        """GNU cat on a PAM service file of the running boot: a missing file exits 1 with ENOENT on stderr."""
        self.trace.append(f"pam:{name}")
        tree = self.lab_pam_files if self.selected == LAB else self.pam_files
        if name not in tree:
            return lab.Result(1, "", f"cat: {PAM_DIR}{name}: No such file or directory")
        return _ok(tree[name])

    def _list_boots(self) -> lab.Result:
        """`journalctl --list-boots -o json`: every boot with a journal, oldest first, ids undashed."""
        self.trace.append("journal:list")
        if self.list_boots_fails:
            return lab.Result(1, "", "Failed to list boots: Input/output error")
        boots = list(self.persisted)
        records = [
            {
                "index": index - (len(boots) - 1),
                "boot_id": boot.replace("-", ""),
                "first_entry": 1000 * (index + 1),
                "last_entry": 1000 * (index + 1) + 999,
            }
            for index, boot in enumerate(boots)
        ]
        return _ok(json.dumps(records, indent=4) + "\n")

    def _read_journal(self, boot: str) -> lab.Result:
        """`journalctl -b ID -o json`: the boot's journal, or the error journalctl gives for a boot with none."""
        self.trace.append(f"journal:read:{boot}")
        if not re.fullmatch(r"[0-9a-f]{32}", boot):
            return lab.Result(1, "", f"Failed to add match '{boot}': Invalid argument")
        for stored, text in self.persisted.items():
            if stored.replace("-", "") == boot:
                return _ok(text)
        return lab.Result(1, "", f"Data from the specified boot ({boot}) is not available")

    def _base64(self, path: str) -> lab.Result:
        """GNU `base64 -w0`: one line, no trailing newline; a missing file exits 1."""
        self.trace.append(f"base64:{path}")
        if path in self.firmware_garbled:
            return _ok("!!not base64!!")
        if path not in self.firmware:
            return lab.Result(1, "", f"base64: {path}: No such file or directory")
        return _ok(base64.b64encode(self.firmware[path]).decode("ascii"))

    def _link_root(self, argv: tuple[str, ...]) -> lab.Result:
        target, link = argv[4], argv[5]
        kind = next(name for name, path in GC_LINKS.items() if path == link)
        if not GC_TARGETS[kind].fullmatch(target):
            raise UnscriptedCommand(argv)
        if not self.gc_dir:
            return lab.Result(1, "", f"ln: failed to create symbolic link '{link}': No such file or directory")
        if kind == self.fail_gc_root:
            return lab.Result(1, "", f"ln: failed to create symbolic link '{link}': Read-only file system")
        self.gc_roots[kind] = target
        self._event(f"root:{kind}")
        return _ok()

    def wake(self, mac: str) -> None:
        self.woken.append(mac)
        self._event("wake")
        if self.powered_off and mac == MAC:
            self.powered_off = False
            self.pending = True


def halmasuit_event(event: Mapping[str, object]) -> dict[str, str]:
    """The journal fields of one halmasuit Event line, as its tracing-JSON carries it."""
    return tracing_fields(json.dumps(event, separators=(",", ":")))


def greeter_fixture(*events: tuple[float, Mapping[str, object]], **kwargs: object) -> FakeGnomon:
    """A lab boot whose greeter event lands at 10 s and whose halmasuit Events land at the given seconds.

    Pid GREETER_PID is running unless kwargs sets live_pids otherwise.
    """
    kwargs.setdefault("live_pids", [GREETER_PID])
    return FakeGnomon(
        greeter_event_at=10,
        lab_journal_extra=[(at, halmasuit_event(event)) for at, event in events],
        **kwargs,
    )


BUILDS_AND_ROOTS = [
    "build:{exp}:toplevel",
    "build:{exp}:uki",
    "root:toplevel",
    "root:uki",
]


def base64_calls(gnomon: FakeGnomon) -> list[tuple[str, ...]]:
    return [argv for _, argv in gnomon.calls if argv[:3] == ("sudo", "-n", "base64")]


def fault_sequence(exp: str) -> list[str]:
    return [
        *(event.format(exp=exp) for event in BUILDS_AND_ROOTS),
        "stage",
        "rm-entry",
        "install",
        f"oneshot:{LAB}",
        "reboot",
        "rm-entry",
    ]


class LabRunnerTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.runs = itertools.count()
        self.state_root = self.tmp

    def run_queue(
        self, names: Sequence[str], gnomon: FakeGnomon, extra: Sequence[str] = ()
    ) -> tuple[int, str, str]:
        self.state_root = self.tmp / f"runs-{next(self.runs)}"
        argv = [
            "--nix-config",
            NIX_CONFIG,
            "--repo-root",
            REPO,
            "--state-root",
            str(self.state_root),
            *extra,
            *names,
        ]
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = lab.main(argv, layer=gnomon, clock=gnomon.clock)
        return code, out.getvalue(), err.getvalue()

    def run_traced(self, name: str, gnomon: FakeGnomon) -> None:
        """Run one experiment through Lab directly so emitted lines land in gnomon.trace."""
        self.state_root = self.tmp / f"runs-{next(self.runs)}"
        runner = lab.Lab(
            gnomon,
            gnomon.clock,
            repo_root=Path(REPO),
            nix_config=Path(NIX_CONFIG),
            state_root=self.state_root,
            wol_iface="enp7s0",
            display_manager="display-manager.service",
            netconsole_port=6666,
            probe_user=PROBE_USER,
            emit=gnomon.say,
        )
        runner.run_experiment(name)

    def single_run_dir(self, name: str) -> Path:
        found = sorted(self.state_root.glob(f"*-{name}"))
        self.assertEqual(len(found), 1, found)
        return found[0]

    def netconsole_lines(self, name: str) -> list[str]:
        return (self.single_run_dir(name) / "netconsole.log").read_text(encoding="utf-8").splitlines()

    def position(self, trace: Sequence[str], prefix: str) -> int:
        matches = [index for index, entry in enumerate(trace) if entry.startswith(prefix)]
        self.assertEqual(len(matches), 1, (prefix, trace))
        return matches[0]

    def test_images_are_built_in_gnomon_store_from_the_pinned_head(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        for kind in ("toplevel", "uki"):
            with self.subTest(kind=kind):
                argv = (
                    "nix",
                    "build",
                    "--eval-store",
                    "auto",
                    "--store",
                    "ssh-ng://gnomon",
                    "--no-link",
                    "--print-out-paths",
                    f"{NIX_CONFIG}#labSystems.gnomon.baseline.config.system.build.{kind}",
                    "--override-input",
                    "halmasuit",
                    f"git+file://{REPO}?rev={REV}",
                )
                self.assertIn(("local", argv), gnomon.calls)

    def test_uki_directory_is_listed_on_gnomon(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertIn(("remote", ("ls", "-1", "/nix/store/aaaa-baseline-uki")), gnomon.calls)

    def test_no_nix_copy_is_issued(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual([argv for _, argv in gnomon.calls if argv[:2] == ("nix", "copy")], [])

    def test_baseline_boots_lab_then_returns_to_default(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            gnomon.events,
            [
                "build:baseline:toplevel",
                "build:baseline:uki",
                "root:toplevel",
                "root:uki",
                "stage",
                "rm-entry",
                "install",
                f"oneshot:{LAB}",
                "reboot",
                "reboot",
                "rm-entry",
            ],
        )
        self.assertEqual(gnomon.woken, [])
        self.assertEqual(gnomon.esp, {DEFAULT, OLD})
        self.assertIsNone(gnomon.oneshot)
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertIn("PASS", (self.single_run_dir("baseline") / "run.log").read_text())

    def test_gc_roots_point_at_both_out_paths_and_survive_success(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            gnomon.gc_roots,
            {
                "toplevel": "/nix/store/aaaa-baseline-toplevel",
                "uki": "/nix/store/aaaa-baseline-uki",
            },
        )
        self.assertIn(
            ("remote", ("sudo", "-n", "install", "-d", "-m", "0755", "/nix/var/nix/gcroots/halmasuit-lab")),
            gnomon.calls,
        )
        self.assertIn(
            (
                "remote",
                (
                    "sudo",
                    "-n",
                    "ln",
                    "-sfnT",
                    "/nix/store/aaaa-baseline-toplevel",
                    "/nix/var/nix/gcroots/halmasuit-lab/toplevel",
                ),
            ),
            gnomon.calls,
        )
        self.assertIn(
            (
                "remote",
                (
                    "sudo",
                    "-n",
                    "ln",
                    "-sfnT",
                    "/nix/store/aaaa-baseline-uki",
                    "/nix/var/nix/gcroots/halmasuit-lab/uki",
                ),
            ),
            gnomon.calls,
        )

    def test_gc_root_failure_stops_before_staging_and_install(self) -> None:
        uki_dir = "/nix/store/aaaa-fault-panic-uki"
        for kind, expected in (
            ("toplevel", ["build:fault-panic:toplevel", "build:fault-panic:uki"]),
            ("uki", ["build:fault-panic:toplevel", "build:fault-panic:uki", "root:toplevel"]),
        ):
            with self.subTest(failing_root=kind):
                gnomon = FakeGnomon(lab_mode="returns", fail_gc_root=kind)
                code, _, err = self.run_queue(["fault-panic"], gnomon)
                self.assertEqual(code, 1)
                self.assertIn(f"point {kind} GC root failed", err)
                self.assertEqual(gnomon.events, expected)
                self.assertNotIn(("remote", ("ls", "-1", uki_dir)), gnomon.calls)
                self.assertNotIn(LAB, gnomon.esp)
                self.assertIsNone(gnomon.oneshot)

    def test_gc_roots_survive_abort_and_only_install_and_ln_touch_them(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", display_manager="inactive")
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("display-manager.service", err)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
        self.assertEqual(
            gnomon.gc_roots,
            {
                "toplevel": "/nix/store/aaaa-fault-panic-toplevel",
                "uki": "/nix/store/aaaa-fault-panic-uki",
            },
        )
        touching = [argv for _, argv in gnomon.calls if any(GC_ROOT_DIR in part for part in argv)]
        self.assertEqual(
            touching,
            [
                ("sudo", "-n", "install", "-d", "-m", "0755", GC_ROOT_DIR),
                ("sudo", "-n", "ln", "-sfnT", "/nix/store/aaaa-fault-panic-toplevel", GC_LINKS["toplevel"]),
                ("sudo", "-n", "ln", "-sfnT", "/nix/store/aaaa-fault-panic-uki", GC_LINKS["uki"]),
            ],
        )

    def test_second_run_replaces_existing_gc_roots(self) -> None:
        old = {"toplevel": "/nix/store/aaaa-old-toplevel", "uki": "/nix/store/aaaa-old-uki"}
        gnomon = FakeGnomon(gc_roots=old)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            gnomon.gc_roots,
            {
                "toplevel": "/nix/store/aaaa-baseline-toplevel",
                "uki": "/nix/store/aaaa-baseline-uki",
            },
        )

    def test_failed_replacement_leaves_the_previous_link_in_place(self) -> None:
        old = {"toplevel": "/nix/store/aaaa-old-toplevel", "uki": "/nix/store/aaaa-old-uki"}
        gnomon = FakeGnomon(gc_roots=old, fail_gc_root="uki")
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(
            gnomon.gc_roots,
            {"toplevel": "/nix/store/aaaa-baseline-toplevel", "uki": "/nix/store/aaaa-old-uki"},
        )

    def test_fault_experiments_return_unaided_after_one_reboot(self) -> None:
        for name in ("fault-initrd", "fault-hang", "fault-panic"):
            with self.subTest(name=name):
                gnomon = FakeGnomon(lab_mode="returns")
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, 0, err)
                self.assertEqual(gnomon.events, fault_sequence(name))
                self.assertEqual(gnomon.woken, [])
                self.assertEqual(gnomon.selected, DEFAULT)

    def test_fault_poweroff_wakes_gnomon_only_after_power_off(self) -> None:
        gnomon = FakeGnomon(lab_mode="poweroff")
        code, _, err = self.run_queue(["fault-poweroff"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            gnomon.events,
            [
                *(event.format(exp="fault-poweroff") for event in BUILDS_AND_ROOTS),
                "stage",
                "rm-entry",
                "install",
                f"oneshot:{LAB}",
                "reboot",
                "wake",
                "rm-entry",
            ],
        )
        self.assertEqual(gnomon.woken, [MAC])
        self.assertEqual(gnomon.selected, DEFAULT)

    def test_queue_stops_at_first_failure(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns")
        code, _, err = self.run_queue(["baseline", "fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("queue stopped", err)
        self.assertEqual(
            gnomon.events,
            [
                *(event.format(exp="baseline") for event in BUILDS_AND_ROOTS),
                "stage",
                "rm-entry",
                "install",
                f"oneshot:{LAB}",
                "reboot",
                "rm-entry",
                "oneshot-clear",
            ],
        )
        self.assertNotIn(LAB, gnomon.esp)
        self.assertIsNone(gnomon.oneshot)

    def test_stale_lab_entry_is_removed_before_install(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns")
        gnomon.esp.add(LAB)
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertLess(gnomon.events.index("rm-entry"), gnomon.events.index("install"))
        self.assertEqual(gnomon.events.count("rm-entry"), 2)
        self.assertNotIn(LAB, gnomon.esp)

    def test_uki_directory_must_hold_exactly_one_image(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", uki_files=(UKI_IMAGE_NAME, "extra.efi"))
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("exactly one", err)
        self.assertNotIn("stage", gnomon.events)

    def test_esp_room_must_cover_image_plus_200_mib(self) -> None:
        image_and_margin = UKI_BYTES + 200 * MIB
        with self.subTest("exactly enough room runs"):
            gnomon = FakeGnomon(lab_mode="returns", esp_free=image_and_margin)
            code, _, err = self.run_queue(["fault-panic"], gnomon)
            self.assertEqual(code, 0, err)
        with self.subTest("one byte short refuses before install"):
            gnomon = FakeGnomon(lab_mode="returns", esp_free=image_and_margin - 1)
            code, _, err = self.run_queue(["fault-panic"], gnomon)
            self.assertEqual(code, 1)
            self.assertIn("ESP has", err)
            self.assertNotIn("install", gnomon.events)
            self.assertNotIn("reboot", gnomon.events)
            self.assertNotIn(LAB, gnomon.esp)

    def test_default_change_on_install_aborts_and_removes_entry(self) -> None:
        gnomon = FakeGnomon(install_moves_default=True)
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("pre-run default", err)
        self.assertNotIn("reboot", gnomon.events)
        self.assertNotIn(f"oneshot:{LAB}", gnomon.events)
        self.assertNotIn(LAB, gnomon.esp)
        self.assertIsNone(gnomon.oneshot)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])

    def test_post_run_record_mismatch_fails(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", return_adds_generation=True)
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("generations", err)
        self.assertNotIn(LAB, gnomon.esp)

    def test_display_manager_must_be_active_after_return(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", display_manager="inactive")
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("display-manager.service", err)
        self.assertNotIn(LAB, gnomon.esp)

    def test_greeter_only_session_proceeds(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", sessions=[("c1", "greeter", "wayland")])
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 0, err)

    def test_tty_session_is_ignored(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", sessions=[("c2", "user", "tty")])
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 0, err)

    def test_logged_in_graphical_session_refuses_without_install_or_reboot(self) -> None:
        for session_type in ("wayland", "x11", "mir"):
            with self.subTest(session_type=session_type):
                gnomon = FakeGnomon(sessions=[("c3", "user", session_type)])
                code, _, err = self.run_queue(["fault-panic"], gnomon)
                self.assertEqual(code, 1)
                self.assertIn("refusing before install", err)
                self.assertEqual(
                    [e for e in gnomon.events if e in ("install", "reboot") or e.startswith("oneshot")],
                    [],
                )
                self.assertNotIn(LAB, gnomon.esp)

    def test_graphical_login_during_lab_boot_refuses_return_reboot(self) -> None:
        gnomon = FakeGnomon(login_on_lab_boot=[("c4", "user", "wayland")])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("refusing before return reboot", err)
        self.assertEqual(gnomon.events.count("reboot"), 1)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
        self.assertNotIn(LAB, gnomon.esp)

    def test_missing_default_entry_refuses_before_install(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns")
        gnomon.default = "nixos-generation-9.efi"
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("default entries", err)
        self.assertNotIn("install", gnomon.events)

    def test_unknown_experiment_is_refused_before_any_action(self) -> None:
        gnomon = FakeGnomon()
        with self.assertRaises(SystemExit) as caught:
            self.run_queue(["baseline", "bogus"], gnomon)
        self.assertEqual(caught.exception.code, 2)
        self.assertEqual(gnomon.calls, [])

    def test_netconsole_port_defaults_to_6666_and_follows_the_option(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.netconsole_ports, [6666])
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon, extra=["--netconsole-port", "7777"])
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.netconsole_ports, [7777])

    def test_bind_failure_refuses_before_any_remote_effect(self) -> None:
        gnomon = FakeGnomon(bind_fails=True)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("netconsole", err)
        self.assertEqual(gnomon.calls, [])
        self.assertEqual(gnomon.events, [])

    def test_listener_starts_before_the_first_build_and_stops_after_pass(self) -> None:
        gnomon = FakeGnomon()
        self.run_traced("baseline", gnomon)
        trace = gnomon.trace
        self.assertEqual(trace[0], "listen:start")
        self.assertLess(self.position(trace, "listen:start"), self.position(trace, "build:baseline:toplevel"))
        self.assertLess(self.position(trace, "say:PASS"), self.position(trace, "listen:stop"))
        self.assertEqual(trace[-1], "listen:stop")
        self.assertFalse(gnomon.listener.open)

    def test_listener_receives_lines_from_build_lab_boot_and_return(self) -> None:
        gnomon = FakeGnomon(
            deliveries={
                "build:baseline:toplevel": [b"build\n"],
                "reboot": [b"reboot\n"],
                "rm-entry": [b"return\n"],
            }
        )
        self.run_traced("baseline", gnomon)
        # rm-entry fires once before install and once after the return, so the
        # second "return" line exists only if the listener was still open at return.
        self.assertEqual(
            self.netconsole_lines("baseline"),
            [
                f"{RECEIVED_STAMP} build",
                f"{RECEIVED_STAMP} return",
                f"{RECEIVED_STAMP} reboot",
                f"{RECEIVED_STAMP} reboot",
                f"{RECEIVED_STAMP} return",
            ],
        )

    def test_listener_stays_open_through_the_abort_steps(self) -> None:
        gnomon = FakeGnomon(
            lab_mode="returns",
            display_manager="inactive",
            deliveries={"oneshot-clear": [b"abort\n"]},
        )
        with self.assertRaises(lab.LabError):
            self.run_traced("fault-panic", gnomon)
        trace = gnomon.trace
        self.assertLess(self.position(trace, "say:FAIL"), self.position(trace, "listen:stop"))
        self.assertLess(
            self.position(trace, "say:aborting"), self.position(trace, "oneshot-clear")
        )
        self.assertEqual(trace[-1], "listen:stop")
        self.assertEqual(self.netconsole_lines("fault-panic"), [f"{RECEIVED_STAMP} abort"])

    def test_listener_is_stopped_when_a_run_fails_before_install(self) -> None:
        gnomon = FakeGnomon(fail_gc_root="uki")
        with self.assertRaises(lab.LabError):
            self.run_traced("fault-panic", gnomon)
        self.assertLess(self.position(gnomon.trace, "say:FAIL"), self.position(gnomon.trace, "listen:stop"))
        self.assertEqual(gnomon.trace[-1], "listen:stop")
        self.assertFalse(gnomon.listener.open)

    def test_firmware_bytes_land_at_the_frozen_run_layout(self) -> None:
        fixtures = firmware_fixtures()
        gnomon = FakeGnomon(firmware=fixtures)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        run = self.single_run_dir("baseline")
        collected = {
            path.relative_to(run).as_posix() for path in (run / "firmware").rglob("*") if path.is_file()
        }
        self.assertEqual(collected, set(FIRMWARE_LAYOUT.values()))
        for remote, relative in FIRMWARE_LAYOUT.items():
            with self.subTest(remote=remote):
                self.assertEqual((run / relative).read_bytes(), fixtures[remote])

    def test_firmware_is_copied_between_the_checked_lab_boot_and_the_return_reboot(self) -> None:
        gnomon = FakeGnomon(firmware=firmware_fixtures())
        self.run_traced("baseline", gnomon)
        trace = gnomon.trace
        reboots = [index for index, entry in enumerate(trace) if entry == "reboot"]
        self.assertEqual(len(reboots), 2, trace)
        booted = self.position(trace, "say:lab entry booted")
        copies = [index for index, entry in enumerate(trace) if entry.startswith("base64:")]
        self.assertEqual(len(copies), len(FIRMWARE_LAYOUT), trace)
        self.assertLess(reboots[0], booted)
        for index in copies:
            with self.subTest(entry=trace[index]):
                self.assertLess(booted, index)
                self.assertLess(index, reboots[1])

    def test_firmware_is_not_copied_without_a_checked_lab_boot(self) -> None:
        cases = (
            ("fault-panic", "returns", 0),
            ("fault-poweroff", "poweroff", 0),
            ("baseline", "returns", 1),
        )
        for name, lab_mode, code_expected in cases:
            with self.subTest(name=name, lab_mode=lab_mode):
                gnomon = FakeGnomon(lab_mode=lab_mode, firmware=firmware_fixtures())
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, code_expected, err)
                self.assertEqual(base64_calls(gnomon), [])
                self.assertFalse((self.single_run_dir(name) / "firmware").exists())

    def test_missing_firmware_file_is_noted_and_collection_goes_on(self) -> None:
        fixtures = firmware_fixtures()
        absent = [remote for remote in fixtures if "/acpi/bgrt/" in remote]
        for remote in absent:
            del fixtures[remote]
        gnomon = FakeGnomon(firmware=fixtures)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        run = self.single_run_dir("baseline")
        lines = (run / "run.log").read_text(encoding="utf-8").splitlines()
        for remote in absent:
            with self.subTest(remote=remote):
                self.assertTrue(
                    any(remote in line and "No such file or directory" in line for line in lines), lines
                )
                self.assertFalse((run / FIRMWARE_LAYOUT[remote]).exists())
        self.assertIn("PASS", lines)
        for remote, relative in FIRMWARE_LAYOUT.items():
            if remote in fixtures:
                with self.subTest(remote=remote):
                    self.assertEqual((run / relative).read_bytes(), fixtures[remote])

    def test_undecodable_firmware_output_is_noted_and_skipped(self) -> None:
        garbled = "/sys/firmware/acpi/fpdt/boot/bootloader_load_ns"
        gnomon = FakeGnomon(firmware=firmware_fixtures(), firmware_garbled=[garbled])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        run = self.single_run_dir("baseline")
        lines = (run / "run.log").read_text(encoding="utf-8").splitlines()
        self.assertTrue(any(garbled in line and "undecodable" in line for line in lines), lines)
        self.assertFalse((run / FIRMWARE_LAYOUT[garbled]).exists())
        self.assertEqual(
            (run / FIRMWARE_LAYOUT["/sys/kernel/boot_params/data"]).read_bytes(),
            firmware_fixtures()["/sys/kernel/boot_params/data"],
        )
        self.assertIn("PASS", lines)

    def test_checked_lab_boot_journal_is_saved_byte_for_byte(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        saved = (self.single_run_dir("baseline") / "journal.json").read_bytes()
        self.assertIsNotNone(gnomon.lab_boot)
        self.assertEqual(saved, gnomon.persisted[gnomon.lab_boot].encode("utf-8"))
        self.assertNotEqual(saved, gnomon.persisted[boot_uuid("boot-1")].encode("utf-8"))
        self.assertNotEqual(saved, gnomon.persisted[gnomon.current_boot].encode("utf-8"))

    def test_unchecked_lab_boot_journal_is_found_through_list_boots(self) -> None:
        for name in ("fault-initrd", "fault-hang", "fault-panic", "fault-poweroff"):
            with self.subTest(name=name):
                lab_mode = "poweroff" if name == "fault-poweroff" else "returns"
                gnomon = FakeGnomon(lab_mode=lab_mode)
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, 0, err)
                saved = (self.single_run_dir(name) / "journal.json").read_bytes()
                self.assertIsNotNone(gnomon.lab_boot)
                self.assertEqual(saved, gnomon.persisted[gnomon.lab_boot].encode("utf-8"))
                self.assertNotEqual(saved, gnomon.persisted[gnomon.current_boot].encode("utf-8"))
                self.assertNotEqual(saved, gnomon.persisted[boot_uuid("older-2")].encode("utf-8"))

    def test_lab_boot_without_journal_is_noted_and_outcome_unchanged(self) -> None:
        cases = (
            ("baseline", "boots", "is not available"),
            ("fault-panic", "returns", "left no journal"),
        )
        for name, lab_mode, reason in cases:
            with self.subTest(name=name):
                gnomon = FakeGnomon(lab_mode=lab_mode, lab_journal=False)
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, 0, err)
                run = self.single_run_dir(name)
                lines = (run / "run.log").read_text(encoding="utf-8").splitlines()
                self.assertIn("PASS", lines)
                self.assertFalse((run / "journal.json").exists())
                noted = [
                    line for line in lines if line.startswith("journal:") and "journal.json not written" in line
                ]
                self.assertTrue(any(reason in line for line in noted), lines)

    def test_journal_is_collected_only_after_gnomon_returns(self) -> None:
        gnomon = FakeGnomon()
        self.run_traced("baseline", gnomon)
        returned = self.position(gnomon.trace, "say:gnomon returned to")
        reads = [index for index, entry in enumerate(gnomon.trace) if entry.startswith("journal:")]
        self.assertEqual(len(reads), 1, gnomon.trace)
        self.assertGreater(reads[0], returned)
        gnomon = FakeGnomon(lab_mode="returns")
        self.run_traced("fault-panic", gnomon)
        returned = self.position(gnomon.trace, "say:gnomon returned to")
        reads = [index for index, entry in enumerate(gnomon.trace) if entry.startswith("journal:")]
        self.assertEqual(len(reads), 2, gnomon.trace)
        for index in reads:
            with self.subTest(entry=gnomon.trace[index]):
                self.assertGreater(index, returned)

    def test_journal_listing_failure_is_noted_and_outcome_unchanged(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns", list_boots_fails=True)
        code, _, err = self.run_queue(["fault-panic"], gnomon)
        self.assertEqual(code, 0, err)
        run = self.single_run_dir("fault-panic")
        lines = (run / "run.log").read_text(encoding="utf-8").splitlines()
        self.assertIn("PASS", lines)
        self.assertTrue(any("list-boots failed" in line for line in lines), lines)
        self.assertFalse((run / "journal.json").exists())

    def probe_record(self, name: str) -> dict:
        return json.loads((self.single_run_dir(name) / "probe.json").read_text(encoding="utf-8"))

    def test_probe_starts_once_on_the_lab_boot_after_the_greeter_is_active(self) -> None:
        gnomon = FakeGnomon()
        self.run_traced("baseline", gnomon)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        trace = gnomon.trace
        reboots = [index for index, entry in enumerate(trace) if entry == "reboot"]
        probe = self.position(trace, "probe:start")
        self.assertLess(self.position(trace, "say:lab entry booted"), probe)
        self.assertLess(probe, reboots[1])
        is_active = ("remote", ("systemctl", "is-active", "display-manager.service"))
        start = ("remote", ("sudo", "-n", "systemctl", "start", PROBE_UNIT))
        self.assertLess(gnomon.calls.index(is_active), gnomon.calls.index(start))

    def test_probe_passes_on_the_probe_users_pam_failure_and_records_it(self) -> None:
        gnomon = FakeGnomon()
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            self.probe_record("baseline"),
            {
                "service": "greetd",
                "pam_files": ["greetd", "login"],
                # greetd includes login three times (auth, account, session); each walk lists its modules.
                "pam_modules": ["pam_unix", "pam_deny", "pam_unix", "pam_unix", "pam_unix"] * 3,
                "lockout": [],
                "nullok_auth": [],
                "refused": None,
                "started": True,
                "unit_returncode": 0,
                "attempts": [{"unit_returncode": 0, "matched": probe_line(PROBE_USER)}],
                "matched": probe_line(PROBE_USER),
                "passed": True,
            },
        )

    def test_probe_user_option_chooses_the_user_whose_failure_passes(self) -> None:
        gnomon = FakeGnomon(probe_log=[probe_line("alice")])
        code, _, err = self.run_queue(["baseline"], gnomon, extra=["--probe-user", "alice"])
        self.assertEqual(code, 0, err)
        self.assertEqual(self.probe_record("baseline")["matched"], probe_line("alice"))
        gnomon = FakeGnomon(probe_log=[probe_line("alice")])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertFalse(self.probe_record("baseline")["passed"])

    def test_probe_is_not_started_on_any_other_experiment(self) -> None:
        for name, lab_mode in (
            ("fault-initrd", "returns"),
            ("fault-hang", "returns"),
            ("fault-panic", "returns"),
            ("fault-poweroff", "poweroff"),
        ):
            with self.subTest(name=name):
                gnomon = FakeGnomon(lab_mode=lab_mode)
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, 0, err)
                self.assertEqual(gnomon.probe_starts, [])
                self.assertFalse(any(PROBE_UNIT in argv for _, argv in gnomon.calls))
                self.assertFalse((self.single_run_dir(name) / "probe.json").exists())

    def test_probe_is_not_started_when_the_lab_boot_never_comes_up(self) -> None:
        gnomon = FakeGnomon(lab_mode="returns")
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertFalse((self.single_run_dir("baseline") / "probe.json").exists())

    def test_probe_is_refused_while_the_greeter_is_not_active_and_the_return_still_runs(self) -> None:
        gnomon = FakeGnomon(display_manager="inactive")
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(gnomon.probe_starts, [])
        record = self.probe_record("baseline")
        self.assertIn("greeter", record["refused"])
        self.assertFalse(record["started"])
        self.assertEqual(record["attempts"], [])
        self.assertIsNone(record["matched"])
        self.assertFalse(record["passed"])
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])

    def test_probe_is_refused_when_the_resolved_stack_holds_a_lockout_module(self) -> None:
        for module in ("pam_faillock", "pam_tally", "pam_tally2"):
            cases = {
                "through the substack": {"greetd": GREETD_PAM, "login": LOGIN_PAM + lockout_line(module)},
                "directly in greetd": {"greetd": GREETD_PAM + lockout_line(module), "login": LOGIN_PAM},
            }
            for where, files in cases.items():
                with self.subTest(module=module, where=where):
                    gnomon = FakeGnomon(lab_pam_files=files)
                    code, _, err = self.run_queue(["baseline"], gnomon)
                    self.assertEqual(code, 1)
                    self.assertEqual(gnomon.probe_starts, [])
                    record = self.probe_record("baseline")
                    self.assertIn(module, record["refused"])
                    self.assertEqual(set(record["lockout"]), {module})
                    self.assertFalse(record["started"])
                    self.assertEqual(record["attempts"], [])
                    self.assertIsNone(record["matched"])
                    self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_probe_is_refused_when_an_auth_line_lets_pam_unix_accept_a_blank_password(self) -> None:
        gnomon = FakeGnomon(lab_pam_files={"greetd": GREETD_PAM, "login": LOGIN_PAM_NULLOK_AUTH})
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertNotIn("probe:start", gnomon.trace)
        record = self.probe_record("baseline")
        entries = [f"login: {UNIX_EARLY_NULLOK}", f"login: {UNIX_NULLOK}"]
        self.assertEqual(record["nullok_auth"], entries)
        self.assertEqual(
            record["refused"],
            "greetd PAM stack lets pam_unix accept a blank password (nullok on auth): " + "; ".join(entries),
        )
        self.assertFalse(record["started"])
        self.assertEqual(record["attempts"], [])
        self.assertIsNone(record["matched"])
        self.assertFalse(record["passed"])
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])

    def test_probe_is_refused_when_the_stack_cannot_be_resolved(self) -> None:
        cases = {
            "greetd file missing": {"login": LOGIN_PAM},
            "substack target missing": {"greetd": GREETD_PAM},
        }
        for where, files in cases.items():
            with self.subTest(where=where):
                gnomon = FakeGnomon(lab_pam_files=files)
                code, _, err = self.run_queue(["baseline"], gnomon)
                self.assertEqual(code, 1)
                self.assertEqual(gnomon.probe_starts, [])
                record = self.probe_record("baseline")
                self.assertIn("PAM", record["refused"])
                self.assertIsNone(record["pam_files"])
                self.assertIsNone(record["lockout"])
                self.assertIsNone(record["nullok_auth"])
                self.assertFalse(record["started"])
                self.assertEqual(record["attempts"], [])
                self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_missing_user_line_fails_the_run_after_the_return(self) -> None:
        cases = {
            "no line": [],
            "another user": [probe_line("alice")],
            "user is a prefix of another name": [probe_line(PROBE_USER + "x")],
            "the user is only the ruser": [
                f"pam_unix(greetd:auth): authentication failure; logname= uid=0 euid=0 tty= ruser={PROBE_USER} rhost=  user=alice"
            ],
            "another service": [probe_line(PROBE_USER).replace("greetd:auth", "login:auth")],
            "a session line, not a failure": [
                f"pam_unix(greetd:session): session opened for user {PROBE_USER}(uid=1000) by (uid=0)"
            ],
        }
        for where, log in cases.items():
            with self.subTest(where=where):
                gnomon = FakeGnomon(probe_log=log)
                code, _, err = self.run_queue(["baseline"], gnomon)
                self.assertEqual(code, 1)
                self.assertIn("probe did not pass", err)
                self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot] * PROBE_MAX_STARTS)
                record = self.probe_record("baseline")
                self.assertTrue(record["started"])
                self.assertEqual(len(record["attempts"]), PROBE_MAX_STARTS)
                self.assertIsNone(record["refused"])
                self.assertIsNone(record["matched"])
                self.assertFalse(record["passed"])
                self.assertEqual(gnomon.events.count("reboot"), 2)
                self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
                self.assertNotIn(LAB, gnomon.esp)

    def test_probe_unit_failure_is_recorded_and_fails_the_run(self) -> None:
        gnomon = FakeGnomon(probe_log=[], probe_rc=1)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        record = self.probe_record("baseline")
        self.assertEqual(record["unit_returncode"], 1)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot] * PROBE_MAX_STARTS)
        self.assertEqual(record["attempts"], [{"unit_returncode": 1, "matched": None}] * PROBE_MAX_STARTS)
        self.assertFalse(record["passed"])
        self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_probe_retries_until_the_line_appears_on_a_later_start(self) -> None:
        gnomon = FakeGnomon(probe_script=[ProbeStart((), 1), ProbeStart((probe_line(PROBE_USER),), 0)])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot] * 2)
        record = self.probe_record("baseline")
        self.assertEqual(
            record["attempts"],
            [
                {"unit_returncode": 1, "matched": None},
                {"unit_returncode": 0, "matched": probe_line(PROBE_USER)},
            ],
        )
        self.assertEqual(record["unit_returncode"], 0)
        self.assertEqual(record["matched"], probe_line(PROBE_USER))
        self.assertTrue(record["passed"])

    def test_no_start_follows_the_start_whose_wait_matched(self) -> None:
        matched = ProbeStart((probe_line(PROBE_USER),), 0)
        gnomon = FakeGnomon(probe_script=[matched, matched])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        self.assertEqual(len(self.probe_record("baseline")["attempts"]), 1)

    def test_each_attempt_records_its_own_return_code_and_match(self) -> None:
        gnomon = FakeGnomon(
            probe_script=[ProbeStart((), 3), ProbeStart((), 2), ProbeStart((probe_line(PROBE_USER),), 0)]
        )
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(
            self.probe_record("baseline")["attempts"],
            [
                {"unit_returncode": 3, "matched": None},
                {"unit_returncode": 2, "matched": None},
                {"unit_returncode": 0, "matched": probe_line(PROBE_USER)},
            ],
        )

    def test_at_most_five_starts_and_the_last_return_code_is_recorded(self) -> None:
        gnomon = FakeGnomon(probe_script=[ProbeStart((), rc) for rc in range(1, 7)])
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("probe did not pass", err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot] * PROBE_MAX_STARTS)
        record = self.probe_record("baseline")
        self.assertEqual(
            record["attempts"],
            [{"unit_returncode": rc, "matched": None} for rc in range(1, PROBE_MAX_STARTS + 1)],
        )
        self.assertEqual(record["unit_returncode"], PROBE_MAX_STARTS)
        self.assertIsNone(record["matched"])
        self.assertFalse(record["passed"])
        self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_each_start_is_followed_by_a_thirty_second_wait(self) -> None:
        gnomon = FakeGnomon(probe_script=[ProbeStart((), 1)] * PROBE_MAX_STARTS)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        first = gnomon.probe_start_times[0]
        self.assertEqual(
            [at - first for at in gnomon.probe_start_times],
            [index * PROBE_WAIT_SECONDS for index in range(PROBE_MAX_STARTS)],
        )

    def test_no_start_begins_once_180_seconds_have_passed_since_the_first(self) -> None:
        # Each start blocks 100 s: the second begins at 130 s, and the third would begin at 260 s, past the deadline.
        gnomon = FakeGnomon(probe_script=[ProbeStart((), 1, seconds=100)] * PROBE_MAX_STARTS)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        first = gnomon.probe_start_times[0]
        self.assertEqual([at - first for at in gnomon.probe_start_times], [0, 130])
        self.assertEqual(len(self.probe_record("baseline")["attempts"]), 2)

    def test_line_from_an_earlier_boot_does_not_pass(self) -> None:
        gnomon = FakeGnomon(probe_log=[])
        gnomon.authpriv[boot_uuid("boot-1")] = [probe_line(PROBE_USER)]
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 1)
        self.assertFalse(self.probe_record("baseline")["passed"])

    def test_lockout_only_on_the_lab_boot_stack_behind_a_substack_refuses_the_probe(self) -> None:
        for module in ("pam_faillock", "pam_tally", "pam_tally2"):
            with self.subTest(module=module):
                lab_files = {"greetd": GREETD_PAM, "login": LOGIN_PAM + lockout_line(module)}
                gnomon = FakeGnomon(lab_pam_files=lab_files)
                code, _, err = self.run_queue(["baseline"], gnomon)
                self.assertEqual(code, 1)
                self.assertEqual(gnomon.probe_starts, [])
                self.assertNotIn("probe:start", gnomon.trace)
                record = self.probe_record("baseline")
                self.assertEqual(set(record["lockout"]), {module})
                self.assertIn(module, record["refused"])
                self.assertFalse(record["started"])
                self.assertEqual(record["attempts"], [])
                self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_lockout_only_on_the_default_boot_stack_does_not_refuse_the_lab_boot_probe(self) -> None:
        default_files = {"greetd": GREETD_PAM, "login": LOGIN_PAM + lockout_line("pam_faillock")}
        gnomon = FakeGnomon(pam_files=default_files)
        code, _, err = self.run_queue(["baseline"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        record = self.probe_record("baseline")
        self.assertEqual(record["lockout"], [])
        self.assertIsNone(record["refused"])
        self.assertTrue(record["started"])
        self.assertTrue(record["passed"])

    def test_pam_stack_is_read_on_the_lab_boot_after_the_lab_entry_is_up(self) -> None:
        gnomon = FakeGnomon()
        self.run_traced("baseline", gnomon)
        trace = gnomon.trace
        reboots = [index for index, entry in enumerate(trace) if entry == "reboot"]
        self.assertEqual(len(reboots), 2, trace)
        booted = self.position(trace, "say:lab entry booted")
        reads = [index for index, entry in enumerate(trace) if entry.startswith("pam:")]
        self.assertEqual({trace[index] for index in reads}, {"pam:greetd", "pam:login"}, trace)
        for index in reads:
            with self.subTest(entry=trace[index]):
                self.assertLess(booted, index)
                self.assertLess(index, reboots[1])


    def run_log(self, name: str) -> list[str]:
        return (self.single_run_dir(name) / "run.log").read_text(encoding="utf-8").splitlines()

    def lab_return_seconds(self, gnomon: FakeGnomon) -> float:
        """Seconds after the lab boot started at which the return reboot was issued."""
        return gnomon.reboot_clock[-1] - gnomon.lab_started_at

    def test_handoff_uses_the_production_hold_and_return(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40)
        code, _, err = self.run_queue([name], gnomon, ["--handoff"])
        self.assertEqual(code, 0, err)
        self.assertTrue(any(line.startswith("camera handoff build:") for line in self.run_log(name)))
        self.assertIn(("remote", HOLD_NEWEST), gnomon.calls)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_matched_uses_the_production_hold_and_return(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40)
        code, _, err = self.run_queue([name], gnomon, ["--matched"])
        self.assertEqual(code, 0, err)
        self.assertIn(("local", ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV, "--matched")), gnomon.calls)
        self.assertTrue(any(line.startswith("matched raster build:") for line in self.run_log(name)))
        self.assertIn(("remote", HOLD_NEWEST), gnomon.calls)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_continuity_one_shot_uses_its_own_build(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40)
        code, _, err = self.run_queue([name], gnomon, ["--continuity"])
        self.assertEqual(code, 0, err)
        self.assertIn(("local", ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV, "--continuity")),
                      gnomon.calls)
        self.assertTrue(any(line.startswith("firmware dissolve and retained DP-3 build:") for line in self.run_log(name)))
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertEqual(gnomon.events.count("reboot"), 2)

    def test_gop_uses_the_handoff_return_and_omits_pixels(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40, firmware=firmware_fixtures())
        code, _, err = self.run_queue([name], gnomon, ["--gop"])
        self.assertEqual(code, 0, err)
        self.assertIn(("local", ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV, "--gop")), gnomon.calls)
        self.assertIn(("remote", HOLD_NEWEST), gnomon.calls)
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertFalse(any("/sys/firmware/acpi/bgrt/image" in args for _, args in gnomon.calls))
        bgrt = self.single_run_dir(name) / "firmware/acpi/bgrt"
        self.assertTrue((bgrt / "status").exists())
        self.assertFalse((bgrt / "image").exists())

    def test_desktop_checks_and_removes_the_one_shot_then_leaves_the_session_running(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(login_on_lab_boot=[("c1", "user", "wayland")], firmware=firmware_fixtures())
        code, _, err = self.run_queue([name], gnomon, ["--desktop"])
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.events.count("reboot"), 1)
        self.assertEqual(gnomon.selected, LAB)
        self.assertEqual(gnomon.default, DEFAULT)
        self.assertEqual(gnomon.esp, {DEFAULT, OLD})
        self.assertIsNone(gnomon.oneshot)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertNotIn(("remote", HOLD_GREETER), gnomon.calls)
        checked = gnomon.calls.index(("remote", ("readlink", "/run/current-system")))
        removed = gnomon.calls.index(("remote", ("sudo", "-n", "rm", "-f", ESP)))
        self.assertLess(checked, removed)
        self.assertIn(("remote", ("ls", "-1", "/nix/var/nix/profiles")), gnomon.calls[removed:])
        run = self.single_run_dir(name)
        self.assertEqual(json.loads((run / "record.json").read_text())["default"], DEFAULT)
        self.assertEqual((run / "desktop.patch").read_text(), "desktop patch from HEAD\n")
        self.assertEqual((run / "journal.json").read_text(), journal_of(gnomon.current_boot))
        self.assertTrue((run / "firmware/acpi/tables/FPDT").exists())

    def test_staged_desktop_preserves_the_normal_boot(self) -> None:
        gnomon = FakeGnomon(firmware=firmware_fixtures())
        code, _, err = self.run_queue(["halmasuit-production"], gnomon, ["--staged-desktop"])
        self.assertEqual(code, 0, err)
        self.assertIn(("local", ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV,
                                 "--staged-desktop")), gnomon.calls)
        self.assertEqual(gnomon.events.count("reboot"), 1)
        self.assertEqual(gnomon.default, DEFAULT)
        self.assertEqual(gnomon.esp, {DEFAULT, OLD})
        self.assertIsNone(gnomon.oneshot)

    def test_live_desktop_returns_control_to_the_user(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(login_on_lab_boot=[("c1", "user", "wayland")], firmware=firmware_fixtures())
        code, _, err = self.run_queue([name], gnomon, ["--continuity-desktop"])
        self.assertEqual(code, 0, err)
        self.assertIn(("local", ("bash", f"{REPO}/tests/hw/build-handoff.sh", REPO, REV,
                                 "--continuity-desktop")), gnomon.calls)
        self.assertEqual(gnomon.events.count("reboot"), 1)
        self.assertEqual(gnomon.selected, LAB)
        self.assertEqual(gnomon.default, DEFAULT)
        self.assertEqual(gnomon.esp, {DEFAULT, OLD})
        self.assertIsNone(gnomon.oneshot)
        self.assertEqual(gnomon.probe_starts, [])

    def test_desktop_requires_only_production_without_camera_or_attended_return(self) -> None:
        name = "halmasuit-production"
        for args in (["baseline"], [name, name], ["--handoff", name], ["--attended", name]):
            with self.subTest(args=args):
                gnomon = FakeGnomon()
                with self.assertRaises(SystemExit) as caught:
                    self.run_queue(args, gnomon, ["--desktop"])
                self.assertEqual(caught.exception.code, 2)
                self.assertEqual(gnomon.calls, [])

    def test_halmasuit_production_holds_the_lab_boot_without_a_probe(self) -> None:
        name = "halmasuit-production"
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40)
        code, _, err = self.run_queue([name], gnomon)
        self.assertEqual(code, 0, err)
        self.assertIn(("remote", HOLD_NEWEST), gnomon.calls)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertFalse(any(PROBE_UNIT in argv for _, argv in gnomon.calls))
        self.assertFalse((self.single_run_dir(name) / "probe.json").exists())
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertIn("PASS", self.run_log(name))

    def test_halmasuit_probes_after_the_hold_and_before_the_return_reboot(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        calls = gnomon.calls
        start = calls.index(("remote", PROBE_START))
        reboots = [index for index, call in enumerate(calls) if call == ("remote", REBOOT)]
        self.assertEqual(len(reboots), 2, calls)
        self.assertTrue(any(call in (("remote", HOLD_GREETER), ("remote", HOLD_NEWEST)) for call in calls[:start]))
        self.assertLess(start, reboots[1])
        # The hold passes at 30 s past the greeter event (10 s), so the probe starts no earlier than 40 s.
        self.assertGreaterEqual(gnomon.probe_start_times[0] - gnomon.lab_started_at, 40)

    def test_halmasuit_stops_the_sampler_after_the_hold_and_before_the_probe(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        calls = gnomon.calls
        stop = calls.index(("remote", SAMPLER_STOP))
        self.assertEqual(calls.count(("remote", SAMPLER_STOP)), 1, calls)
        last_hold = max(
            index
            for index, call in enumerate(calls)
            if call in (("remote", HOLD_GREETER), ("remote", HOLD_NEWEST))
            and index < calls.index(("remote", PROBE_START))
        )
        self.assertLess(last_hold, stop)
        self.assertLess(stop, calls.index(("remote", PROBE_START)))
        self.assertIn("stopped lab-crc.service after the hold", self.run_log("halmasuit"))

    def test_a_failed_sampler_stop_is_noted_and_the_probe_still_runs(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED), sampler_stop_rc=1)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        lines = [line for line in self.run_log("halmasuit") if line.startswith("could not stop lab-crc.service")]
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("Access denied", lines[0])

    def test_the_sampler_runs_on_when_the_hold_expires_or_no_probe_follows(self) -> None:
        expired = greeter_fixture(lab_journal_ends_at=39.9)
        self.run_queue(["halmasuit"], expired)
        self.assertNotIn(("remote", SAMPLER_STOP), expired.calls)
        production = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=40)
        code, _, err = self.run_queue(["halmasuit-production"], production)
        self.assertEqual(code, 0, err)
        self.assertNotIn(("remote", SAMPLER_STOP), production.calls)

    def test_halmasuit_probe_record_holds_the_greeter_fields(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        matched = probe_line(PROBE_USER, "halmasuit")
        self.assertEqual(
            self.probe_record("halmasuit"),
            {
                "service": "halmasuit",
                "pam_files": ["halmasuit"],
                "pam_modules": ["pam_unix", "pam_deny", "pam_unix", "pam_unix", "pam_unix"],
                "lockout": [],
                "nullok_auth": [],
                "refused": None,
                "started": True,
                "unit_returncode": 0,
                "attempts": [{"unit_returncode": 0, "matched": matched}],
                "matched": matched,
                "passed": True,
                "greeter_pid": GREETER_PID,
                "greeter_alive": True,
                "greeter_death": None,
            },
        )

    def test_halmasuit_probe_checks_the_greeter_once_ten_seconds_after_the_matched_line(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        self.run_traced("halmasuit", gnomon)
        self.assertEqual(gnomon.probe_query_times, [gnomon.probe_start_times[0] + GREETER_SETTLE_SECONDS])
        self.assertIn(("remote", ("test", "-d", f"/proc/{GREETER_PID}")), gnomon.calls)

    def test_halmasuit_probe_passes_with_a_surviving_greeter_and_an_earlier_death(self) -> None:
        gnomon = greeter_fixture((5, DIED_PRE_AUTH), (12, SPAWNED))
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertIsNone(self.probe_record("halmasuit")["greeter_death"])

    def test_halmasuit_probe_refuses_before_any_start_on_a_lockout_blank_or_unresolvable_stack(self) -> None:
        lockout = {"halmasuit": LOGIN_PAM + lockout_line("pam_faillock")}
        cases = {
            "lockout in the halmasuit file": lockout,
            "lockout behind the substack": {
                "halmasuit": HALMASUIT_SUBSTACK,
                "login": LOGIN_PAM + lockout_line("pam_faillock"),
            },
            "nullok on an auth line": {"halmasuit": LOGIN_PAM_NULLOK_AUTH},
            "halmasuit file missing": {"login": LOGIN_PAM},
            "substack target missing": {"halmasuit": HALMASUIT_SUBSTACK},
        }
        for where, files in cases.items():
            with self.subTest(where=where):
                gnomon = greeter_fixture((12, SPAWNED), lab_pam_files=files)
                code, _, err = self.run_queue(["halmasuit"], gnomon)
                self.assertEqual(code, 1)
                self.assertEqual(gnomon.probe_starts, [])
                self.assertNotIn("probe:start", gnomon.trace)
                record = self.probe_record("halmasuit")
                self.assertIsNotNone(record["refused"])
                self.assertFalse(record["started"])
                self.assertEqual(record["attempts"], [])
                self.assertIsNone(record["matched"])
                self.assertFalse(record["passed"])
                self.assertEqual(gnomon.events.count("reboot"), 2)
                self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])

    def test_expired_hold_writes_a_refused_probe_and_starts_no_probe(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED), lab_journal_ends_at=39.9)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(gnomon.probe_starts, [])
        record = self.probe_record("halmasuit")
        self.assertIn("hold expired", record["refused"])
        self.assertFalse(record["started"])
        self.assertFalse(record["passed"])
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertTrue(any(line.startswith("FAIL: lab boot hold expired") for line in self.run_log("halmasuit")))

    def test_halmasuit_probe_does_not_wait_on_the_display_manager(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED), display_manager="inactive")
        self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(gnomon.probe_starts, [gnomon.lab_boot])
        record = self.probe_record("halmasuit")
        self.assertIsNone(record["refused"])
        self.assertTrue(record["started"])
        self.assertTrue(record["passed"])

    def test_halmasuit_probe_fails_after_the_return_when_the_greeter_did_not_survive(self) -> None:
        unreachable = "ssh: connect to host gnomon port 22: Connection timed out"
        cases = {
            "no greeter_spawned": (greeter_fixture(), {}),
            "gone pid": (greeter_fixture((12, SPAWNED), live_pids=[]), {"greeter_alive": False}),
            "pre-auth death after the spawn": (
                greeter_fixture((12, SPAWNED), (15, DIED_PRE_AUTH)),
                {"greeter_death": DIED_PRE_AUTH},
            ),
            "terminated after the spawn": (
                greeter_fixture((12, SPAWNED), (15, TERMINATED)),
                {"greeter_death": TERMINATED},
            ),
            "liveness rc other than 0 or 1": (
                greeter_fixture((12, SPAWNED), proc_error=unreachable),
                {"greeter_alive": None},
            ),
            "the greeter query fails": (
                greeter_fixture((12, SPAWNED), probe_query_fails=True),
                {"greeter_pid": None},
            ),
            "a greetd line": (
                greeter_fixture((12, SPAWNED), probe_log=[probe_line(PROBE_USER, "greetd")]),
                {"matched": None},
            ),
            "another user's line": (
                greeter_fixture((12, SPAWNED), probe_log=[probe_line("alice", "halmasuit")]),
                {"matched": None},
            ),
            "a session line": (
                greeter_fixture(
                    (12, SPAWNED),
                    probe_log=[
                        f"pam_unix(halmasuit:session): session opened for user {PROBE_USER}(uid=1000) by (uid=0)"
                    ],
                ),
                {"matched": None},
            ),
        }
        for where, (gnomon, expected) in cases.items():
            with self.subTest(where=where):
                code, _, err = self.run_queue(["halmasuit"], gnomon)
                self.assertEqual(code, 1)
                self.assertIn("probe did not pass", err)
                record = self.probe_record("halmasuit")
                self.assertIsNone(record["refused"])
                self.assertFalse(record["passed"])
                for key, value in expected.items():
                    self.assertEqual(record[key], value)
                self.assertEqual(gnomon.events.count("reboot"), 2)
                self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
                self.assertNotIn(LAB, gnomon.esp)
                self.assertTrue(any(line.startswith("FAIL: probe did not pass") for line in self.run_log("halmasuit")))

    def test_halmasuit_liveness_rc_failure_names_its_rc_and_stderr(self) -> None:
        unreachable = "ssh: connect to host gnomon port 22: Connection timed out"
        gnomon = greeter_fixture((12, SPAWNED), proc_error=unreachable)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("rc 255", err)
        self.assertIn(unreachable, err)

    def test_halmasuit_greeter_check_reads_the_hold_query_once_after_the_probe_starts(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        self.run_queue(["halmasuit"], gnomon)
        after = gnomon.calls.index(("remote", PROBE_START))
        self.assertEqual(gnomon.calls[after:].count(("remote", HOLD_GREETER)), 1)
        self.assertEqual(len(gnomon.probe_query_times), 1)

    def test_halmasuit_probe_on_a_lab_image_writes_no_greetd_line(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        self.run_traced("halmasuit", gnomon)
        lines = gnomon.authpriv[gnomon.lab_boot]
        self.assertTrue(lines)
        self.assertTrue(all("pam_unix(halmasuit:auth)" in line for line in lines), lines)

    def test_return_reboot_follows_the_hold_and_the_probe_after_the_greeter_event(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.lab_return_seconds(gnomon), HALMASUIT_RETURN_SECONDS)
        saved = (self.single_run_dir("halmasuit") / "journal.json").read_text(encoding="utf-8")
        self.assertIn("foreground_changed", saved)

    def test_every_journal_json_read_carries_all(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED), lab_journal_ends_at=40)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        json_reads = [
            argv
            for kind, argv in gnomon.calls
            if kind == "remote" and "journalctl" in argv and "json" in argv and "--list-boots" not in argv
        ]
        self.assertIn(HOLD_GREETER, json_reads)
        self.assertIn(HOLD_NEWEST, json_reads)
        self.assertTrue(any(argv[4] != "0" for argv in json_reads), json_reads)
        for argv in json_reads:
            with self.subTest(argv=argv):
                self.assertIn("--all", argv)

    def test_greeter_entry_over_4096_bytes_still_holds_and_saves_its_full_message(self) -> None:
        padded = json.dumps({**GREETER_EVENT, "pad": "x" * 5000}, separators=(",", ":"))
        fields = tracing_fields(padded)
        self.assertGreater(len(fields["MESSAGE"].encode("utf-8")), 4096)
        gnomon = FakeGnomon(
            lab_journal_extra=[(10, fields), (12, halmasuit_event(SPAWNED))], live_pids=[GREETER_PID]
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.lab_return_seconds(gnomon), HALMASUIT_RETURN_SECONDS)
        saved = (self.single_run_dir("halmasuit") / "journal.json").read_text(encoding="utf-8")
        records = [json.loads(line) for line in saved.splitlines()]
        saved_messages = [record.get("MESSAGE") for record in records if record.get("MESSAGE") == fields["MESSAGE"]]
        self.assertEqual(saved_messages, [fields["MESSAGE"]])

    def test_twenty_nine_point_nine_seconds_keeps_the_hold_until_the_deadline(self) -> None:
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=39.9)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        self.assertIn("lab boot hold expired", err)
        self.assertEqual(self.lab_return_seconds(gnomon), HOLD_DEADLINE_SECONDS)
        lines = self.run_log("halmasuit")
        self.assertTrue(any(line.startswith("hold expired:") and "29.9 s" in line for line in lines), lines)

    def test_deadline_expiry_still_returns_collects_firmware_and_journal_then_fails(self) -> None:
        gnomon = FakeGnomon(greeter_event_at=10, lab_journal_ends_at=39.9, firmware=firmware_fixtures())
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        run = self.single_run_dir("halmasuit")
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertEqual(gnomon.selected, DEFAULT)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
        self.assertNotIn(LAB, gnomon.esp)
        self.assertTrue((run / "journal.json").exists())
        self.assertTrue((run / "firmware" / "acpi" / "tables" / "FPDT").exists())
        lines = self.run_log("halmasuit")
        self.assertNotIn("PASS", lines)
        self.assertTrue(any(line.startswith("FAIL: lab boot hold expired") for line in lines), lines)

    def test_one_deadline_bounds_the_greeter_wait_and_the_thirty_seconds_together(self) -> None:
        gnomon = FakeGnomon(greeter_event_at=290)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(self.lab_return_seconds(gnomon), HOLD_DEADLINE_SECONDS)
        lines = self.run_log("halmasuit")
        self.assertTrue(any(line.startswith("hold expired:") and "10.0 s" in line for line in lines), lines)

    def test_only_the_halmasuit_greeter_event_satisfies_the_hold(self) -> None:
        cases = {
            "another unit's greeter event": tracing_fields(
                json.dumps(GREETER_EVENT, separators=(",", ":")), unit="other.service"
            ),
            "halmasuit's session event": tracing_fields(
                json.dumps({"event": "foreground_changed", "to": "session"}, separators=(",", ":"))
            ),
            "halmasuit's frame event": tracing_fields(json.dumps({"event": "frame_rendered"})),
            "a plain halmasuit tracing line": {
                "_SYSTEMD_UNIT": HALMASUIT_UNIT,
                "MESSAGE": json.dumps(
                    {
                        "timestamp": "2026-10-22T12:00:10.000000Z",
                        "level": "INFO",
                        "fields": {"message": "greeter ready"},
                        "target": "halmasuit::greeter",
                    },
                    separators=(",", ":"),
                ),
            },
            "non-JSON halmasuit text": {
                "_SYSTEMD_UNIT": HALMASUIT_UNIT,
                "MESSAGE": "foreground changed to greeter",
            },
        }
        for where, fields in cases.items():
            with self.subTest(where=where):
                gnomon = FakeGnomon(lab_journal_extra=[(5, fields)])
                code, _, err = self.run_queue(["halmasuit"], gnomon)
                self.assertEqual(code, 1)
                self.assertEqual(self.lab_return_seconds(gnomon), HOLD_DEADLINE_SECONDS)
                self.assertTrue(
                    any(
                        line.startswith("hold expired:")
                        and "no halmasuit.service foreground_changed to greeter event" in line
                        for line in self.run_log("halmasuit")
                    )
                )

    def test_unreachable_hold_queries_count_as_not_yet(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED), hold_query_failures=2)
        code, _, err = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.lab_return_seconds(gnomon), HALMASUIT_RETURN_SECONDS)

    def test_a_hold_query_that_fails_to_the_deadline_names_its_failure_in_the_reason(self) -> None:
        gnomon = FakeGnomon(greeter_event_at=10, hold_query_failures=10_000)
        code, _, _ = self.run_queue(["halmasuit"], gnomon)
        self.assertEqual(code, 1)
        self.assertEqual(self.lab_return_seconds(gnomon), HOLD_DEADLINE_SECONDS)
        lines = [line for line in self.run_log("halmasuit") if line.startswith("hold expired:")]
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("rc 255", lines[0])
        self.assertIn("No route to host", lines[0])

    def test_hold_queries_run_on_the_lab_boot_before_the_return_reboot(self) -> None:
        gnomon = greeter_fixture((12, SPAWNED))
        self.run_traced("halmasuit", gnomon)
        hold_calls = (("remote", HOLD_GREETER), ("remote", HOLD_NEWEST))
        hold = [index for index, call in enumerate(gnomon.calls) if call in hold_calls]
        reboots = [index for index, call in enumerate(gnomon.calls) if call == ("remote", REBOOT)]
        self.assertEqual(len(reboots), 2, gnomon.calls)
        self.assertGreater(hold[0], reboots[0])
        self.assertLess(hold[-1], reboots[1])

    def test_hold_queries_are_not_issued_on_other_experiments(self) -> None:
        for name, lab_mode in (
            ("baseline", "boots"),
            ("fault-panic", "returns"),
            ("fault-poweroff", "poweroff"),
        ):
            with self.subTest(name=name):
                gnomon = FakeGnomon(lab_mode=lab_mode, greeter_event_at=10)
                code, _, err = self.run_queue([name], gnomon)
                self.assertEqual(code, 0, err)
                self.assertNotIn(("remote", HOLD_GREETER), gnomon.calls)
                self.assertNotIn(("remote", HOLD_NEWEST), gnomon.calls)

    def test_attended_refuses_unless_the_experiments_are_exactly_halmasuit(self) -> None:
        cases = (
            ["baseline"],
            ["halmasuit-production"],
            ["halmasuit", "baseline"],
            ["halmasuit", "halmasuit"],
        )
        for names in cases:
            with self.subTest(names=names):
                gnomon = FakeGnomon()
                err = io.StringIO()
                with self.assertRaises(SystemExit) as caught, contextlib.redirect_stderr(err):
                    lab.main(
                        [
                            "--nix-config",
                            NIX_CONFIG,
                            "--repo-root",
                            REPO,
                            "--state-root",
                            str(self.tmp / "refused"),
                            "--attended",
                            *names,
                        ],
                        layer=gnomon,
                        clock=gnomon.clock,
                    )
                self.assertEqual(caught.exception.code, 2)
                self.assertIn(ATTENDED_REFUSAL, err.getvalue())
                self.assertEqual(gnomon.calls, [])
                self.assertFalse((self.tmp / "refused").exists())

    def test_login_is_seen_in_either_event_order(self) -> None:
        orders = {
            "session_opened first": (SESSION_OPENED, SESSION_FIRST_FRAME),
            "session_client_first_frame first": (SESSION_FIRST_FRAME, SESSION_OPENED),
        }
        for order, (first, second) in orders.items():
            with self.subTest(order=order):
                gnomon = greeter_fixture((60, first), (61, second), return_file_at=200)
                code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
                self.assertEqual(code, 0, err)
                self.assertGreaterEqual(self.lab_return_seconds(gnomon), 200)
                run_directory = self.single_run_dir("halmasuit")
                self.assertEqual(set(gnomon.return_checks), {str(run_directory / RETURN_FILE)})
                self.assertIn("PASS", self.run_log("halmasuit"))

    def test_one_event_alone_is_not_a_login(self) -> None:
        cases = {
            "no event": [],
            "session_opened alone": [(60, SESSION_OPENED)],
            "session_client_first_frame alone": [(60, SESSION_FIRST_FRAME)],
        }
        for where, events in cases.items():
            with self.subTest(where=where):
                gnomon = greeter_fixture(*events)
                code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
                self.assertEqual(code, 1)
                self.assertIn("attended login did not happen: no login within 1800 seconds", err)
                self.assertGreaterEqual(self.lab_return_seconds(gnomon), ATTENDED_LOGIN_SECONDS)
                self.assertEqual(gnomon.events.count("reboot"), 2)
                self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
                self.assertNotIn(LAB, gnomon.esp)

    def test_return_waits_for_the_file_with_no_deadline_after_a_login(self) -> None:
        gnomon = greeter_fixture((60, SESSION_OPENED), (61, SESSION_FIRST_FRAME), return_file_at=3000)
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 0, err)
        self.assertGreaterEqual(self.lab_return_seconds(gnomon), 3000)

    def test_return_file_before_a_login_returns_gnomon_then_fails(self) -> None:
        gnomon = greeter_fixture((60, SESSION_OPENED), (61, SESSION_FIRST_FRAME), return_file_at=50)
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 1)
        self.assertIn("attended login did not happen: the return file appeared before a login", err)
        self.assertGreaterEqual(self.lab_return_seconds(gnomon), 50)
        self.assertLess(self.lab_return_seconds(gnomon), 60)
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertEqual(gnomon.events[-2:], ["rm-entry", "oneshot-clear"])
        self.assertNotIn(LAB, gnomon.esp)
        lines = self.run_log("halmasuit")
        self.assertIn(
            f"no attended login: the return file appeared before a login; returning gnomon to {DEFAULT}",
            lines,
        )
        self.assertIn("FAIL: attended login did not happen: the return file appeared before a login", lines)

    def test_return_file_before_a_login_keeps_the_graphical_session_refusal(self) -> None:
        gnomon = greeter_fixture(
            (60, SESSION_OPENED),
            (61, SESSION_FIRST_FRAME),
            return_file_at=50,
            login_on_lab_boot=[("c6", "user", "wayland")],
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 1)
        self.assertIn("refusing before return reboot", err)
        self.assertEqual(gnomon.events.count("reboot"), 1)

    def test_return_follows_the_file_with_a_graphical_session_logged_in(self) -> None:
        gnomon = greeter_fixture(
            (60, SESSION_OPENED),
            (61, SESSION_FIRST_FRAME),
            return_file_at=200,
            login_on_lab_boot=[("c5", "user", "wayland")],
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertGreaterEqual(self.lab_return_seconds(gnomon), 200)

    def test_failed_journal_query_counts_as_not_yet(self) -> None:
        gnomon = greeter_fixture(
            (61, SESSION_OPENED),
            (62, SESSION_FIRST_FRAME),
            return_file_at=200,
            journal_outage=(60, 90),
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 0, err)
        self.assertGreaterEqual(self.lab_return_seconds(gnomon), 200)
        self.assertTrue(any(line.startswith("session is up on gnomon") for line in self.run_log("halmasuit")))

    def test_failed_journal_query_to_the_deadline_names_its_failure(self) -> None:
        gnomon = greeter_fixture(
            (61, SESSION_OPENED),
            (62, SESSION_FIRST_FRAME),
            journal_outage=(60, RUN_CAP_SECONDS),
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 1)
        lines = [line for line in self.run_log("halmasuit") if line.startswith("no attended login:")]
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("no login within 1800 seconds", lines[0])
        self.assertIn("rc 255", lines[0])
        self.assertIn("No route to host", lines[0])

    def test_hold_expiry_in_attended_mode_waits_for_no_login(self) -> None:
        gnomon = greeter_fixture(lab_journal_ends_at=39.9)
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 1)
        self.assertEqual(gnomon.return_checks, [])
        lines = self.run_log("halmasuit")
        self.assertFalse(any(line.startswith("greeter is up") for line in lines), lines)
        self.assertTrue(any(line.startswith("hold expired:") for line in lines), lines)
        self.assertEqual(gnomon.events.count("reboot"), 2)
        self.assertTrue(any(line.startswith("FAIL: lab boot hold expired") for line in lines), lines)

    def test_attended_runs_no_probe_and_logs_the_hand_off_and_collection(self) -> None:
        gnomon = greeter_fixture(
            (60, SESSION_OPENED),
            (61, SESSION_FIRST_FRAME),
            return_file_at=200,
            firmware=firmware_fixtures(),
        )
        code, _, err = self.run_queue(["halmasuit"], gnomon, extra=["--attended"])
        self.assertEqual(code, 0, err)
        self.assertEqual(gnomon.probe_starts, [])
        self.assertFalse(any(PROBE_UNIT in argv for _, argv in gnomon.calls))
        self.assertEqual(gnomon.events.count("sampler-stop"), 1)
        self.assertLess(
            gnomon.trace.index("sampler-stop"), gnomon.trace.index("reboot", gnomon.trace.index("sampler-stop"))
        )
        run_directory = self.single_run_dir("halmasuit")
        self.assertFalse((run_directory / "probe.json").exists())
        self.assertTrue((run_directory / "journal.json").exists())
        self.assertTrue((run_directory / "firmware" / "acpi" / "tables" / "FPDT").exists())
        lines = self.run_log("halmasuit")
        self.assertTrue(any(line.startswith("greeter is up on gnomon") for line in lines), lines)
        touch = f"touch {run_directory / RETURN_FILE}"
        self.assertTrue(
            any(line.startswith("session is up on gnomon") and line.endswith(touch) for line in lines),
            lines,
        )
        self.assertEqual(lines[-1], "PASS")


class NetconsoleLogTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "netconsole.log"

    def write(self, *datagrams: bytes) -> list[str]:
        log = lab.NetconsoleLog(self.path)
        try:
            for datagram in datagrams:
                log.record(RECEIVED, datagram)
        finally:
            log.close()
        return self.path.read_text(encoding="utf-8").splitlines()

    def test_each_line_is_prefixed_with_the_receive_time(self) -> None:
        lines = self.write(b"6,1234,5678901,-;nvidia-drm 0000:01:00.0: probe\n")
        self.assertEqual(lines, [f"{RECEIVED_STAMP} 6,1234,5678901,-;nvidia-drm 0000:01:00.0: probe"])

    def test_datagram_lines_split_into_one_line_each(self) -> None:
        lines = self.write(b"6,1,1,-;first\n6,2,2,-;second\n")
        self.assertEqual(lines, [f"{RECEIVED_STAMP} 6,1,1,-;first", f"{RECEIVED_STAMP} 6,2,2,-;second"])

    def test_last_line_without_newline_is_kept(self) -> None:
        self.assertEqual(self.write(b"a\nb"), [f"{RECEIVED_STAMP} a", f"{RECEIVED_STAMP} b"])

    def test_empty_datagram_writes_nothing(self) -> None:
        self.assertEqual(self.write(b""), [])

    def test_undecodable_bytes_are_replaced(self) -> None:
        self.assertEqual(self.write(b"x\xffy\n"), [f"{RECEIVED_STAMP} x�y"])

    def test_each_datagram_is_flushed_before_the_next_arrives(self) -> None:
        log = lab.NetconsoleLog(self.path)
        self.addCleanup(log.close)
        log.record(RECEIVED, b"kept\n")
        self.assertEqual(self.path.read_text(encoding="utf-8"), f"{RECEIVED_STAMP} kept\n")


class NetconsoleListenerTest(unittest.TestCase):
    def free_port(self) -> int:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.bind(("", 0))
            return sock.getsockname()[1]

    def test_loopback_datagram_reaches_the_callback_until_stopped(self) -> None:
        port = self.free_port()
        received: list[tuple[datetime, bytes]] = []
        arrived = threading.Event()

        def on_datagram(at: datetime, payload: bytes) -> None:
            received.append((at, payload))
            arrived.set()

        before = datetime.now(timezone.utc)
        listener = lab.SystemLayer().netconsole(port, on_datagram)
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sender:
                sender.sendto(b"6,1,1,-;hello\n", ("127.0.0.1", port))
            self.assertTrue(arrived.wait(timeout=10))
        finally:
            listener.stop()
        after = datetime.now(timezone.utc)
        at, payload = received[0]
        self.assertEqual(payload, b"6,1,1,-;hello\n")
        self.assertEqual(at.utcoffset(), timedelta(0))
        self.assertLessEqual(before, at)
        self.assertLessEqual(at, after)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as rebind:
            rebind.bind(("", port))

    def test_port_already_in_use_is_a_lab_error(self) -> None:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as held:
            held.bind(("", 0))
            port = held.getsockname()[1]
            with self.assertRaises(lab.LabError) as caught:
                lab.SystemLayer().netconsole(port, lambda at, payload: None)
        self.assertIn(f"UDP port {port}", str(caught.exception))


class MagicPacketTest(unittest.TestCase):
    def test_packet_is_six_ff_bytes_then_the_mac_sixteen_times(self) -> None:
        packet = lab.magic_packet(MAC)
        mac_bytes = bytes([0x02, 0x00, 0x00, 0x0A, 0x0B, 0x0C])
        self.assertEqual(packet, b"\xff" * 6 + mac_bytes * 16)
        self.assertEqual(len(packet), 102)


class BootctlParseTest(unittest.TestCase):
    def test_names_every_entry_and_the_single_default(self) -> None:
        entries, default = lab.parse_bootctl_list(bootctl_json([DEFAULT, OLD], [DEFAULT]))
        self.assertEqual(entries, [DEFAULT, OLD])
        self.assertEqual(default, DEFAULT)

    def test_loader_reported_and_auto_records_are_not_entries(self) -> None:
        listing = bootctl_json([DEFAULT, OLD], [DEFAULT], reported=[DEFAULT, OLD, PRUNED, LAB])
        entries, default = lab.parse_bootctl_list(listing)
        self.assertEqual(entries, [DEFAULT, OLD])
        self.assertEqual(default, DEFAULT)

    def test_no_default_is_refused(self) -> None:
        with self.assertRaises(lab.LabError):
            lab.parse_bootctl_list(bootctl_json([DEFAULT, OLD], []))

    def test_two_defaults_are_refused(self) -> None:
        with self.assertRaises(lab.LabError):
            lab.parse_bootctl_list(bootctl_json([DEFAULT, OLD], [DEFAULT, OLD]))

    def test_title_text_is_not_the_default_marker(self) -> None:
        listing = json.dumps(
            [{"id": DEFAULT, "title": "NixOS Generation 7 (default) (not reported/new)", "isDefault": False}]
        )
        with self.assertRaises(lab.LabError):
            lab.parse_bootctl_list(listing)

    def test_text_without_json_is_refused(self) -> None:
        with self.assertRaises(lab.LabError):
            lab.parse_bootctl_list("NixOS Generation 7 (default)\n")

    def test_generations_are_the_system_profile_numbers(self) -> None:
        self.assertEqual(
            lab.parse_generations("system-7-link\nsystem-6-link\nsystem-link\ncurrent\n"),
            (6, 7),
        )


class BootListParseTest(unittest.TestCase):
    FIRST = "0123456789abcdef0123456789abcdef"
    SECOND = "fedcba9876543210fedcba9876543210"

    def test_boot_ids_come_back_in_listing_order_as_printed(self) -> None:
        listing = json.dumps(
            [
                {"index": -1, "boot_id": self.FIRST, "first_entry": 1, "last_entry": 2},
                {"index": 0, "boot_id": self.SECOND, "first_entry": 3, "last_entry": 4},
            ]
        )
        self.assertEqual(lab.parse_boot_list(listing), [self.FIRST, self.SECOND])

    def test_text_without_json_is_refused(self) -> None:
        with self.assertRaises(lab.LabError):
            lab.parse_boot_list("Failed to list boots\n")

    def test_records_without_boot_ids_are_refused(self) -> None:
        for listing in (json.dumps({"boot_id": self.FIRST}), json.dumps([{"index": 0}])):
            with self.subTest(listing=listing):
                with self.assertRaises(lab.LabError):
                    lab.parse_boot_list(listing)


class GreeterEventParseTest(unittest.TestCase):
    def entry(self, **fields: str) -> dict[str, str]:
        return journal_entry(boot_uuid("lab").replace("-", ""), 10, fields)

    def test_halmasuit_greeter_event_in_tracing_json_is_the_hold_event(self) -> None:
        self.assertTrue(lab._is_greeter_event(self.entry(**GREETER_FIELDS)))

    def test_only_halmasuit_service_entries_are_the_hold_event(self) -> None:
        other = self.entry(**tracing_fields(json.dumps(GREETER_EVENT), unit="other.service"))
        self.assertFalse(lab._is_greeter_event(other))
        unitless = self.entry(**{key: value for key, value in GREETER_FIELDS.items() if key != "_SYSTEMD_UNIT"})
        self.assertFalse(lab._is_greeter_event(unitless))

    def test_other_halmasuit_events_and_states_are_not_the_hold_event(self) -> None:
        for where, inner in (
            ("session", {"event": "foreground_changed", "to": "session"}),
            ("frame", {"event": "frame_rendered"}),
            ("greeter as a state name", {"event": "greeter_started"}),
            ("a JSON value that is not an event", ["foreground_changed", "greeter"]),
        ):
            with self.subTest(where=where):
                fields = tracing_fields(json.dumps(inner))
                self.assertFalse(lab._is_greeter_event(self.entry(**fields)))

    def test_plain_text_and_malformed_messages_are_not_the_hold_event(self) -> None:
        messages = (
            "foreground changed to greeter",
            json.dumps({"timestamp": "t", "level": "INFO", "fields": {"message": "greeter"}}),
            json.dumps({"timestamp": "t", "level": "INFO", "fields": {"json": "not json"}}),
            json.dumps({"timestamp": "t", "level": "INFO", "fields": "greeter"}),
            json.dumps(["foreground_changed", "greeter"]),
        )
        for message in messages:
            with self.subTest(message=message):
                fields = {"_SYSTEMD_UNIT": HALMASUIT_UNIT, "MESSAGE": message}
                self.assertFalse(lab._is_greeter_event(self.entry(**fields)))

    def test_a_byte_list_message_is_not_the_hold_event(self) -> None:
        fields = {"_SYSTEMD_UNIT": HALMASUIT_UNIT, "MESSAGE": [123, 125]}
        self.assertFalse(lab._is_greeter_event(self.entry(**fields)))


if __name__ == "__main__":
    unittest.main()
