# Wayland VM snapshot lab

**Keep the current gates on fresh boots.** QEMU restored a paused headless
machine twice, but left both runs' host-side changes intact. The protocol
VMs also bake different test clients into their system closures. Loading
one VM's RAM for another test would run the wrong client and could replay
old journal evidence.

## Run the opt-in probe

Run from the repository root as an unprivileged user on x86_64 Linux.
Use Python 3, Nix with `nix-command` and writable `/dev/shm`.

```sh
python3 tests/snapshot-lab/probe.py
```

The probe resolves only `qemu_test` and `virtiofsd` offline from the
`flake.lock` nixpkgs tree. It needs those paths already in the local Nix
store and prints the revision and tool paths for comparison. It never
evaluates the project flake or builds a driver. A missing input fails
the run.

Each invocation creates private temporary disks, sockets and three dummy
export directories under `/dev/shm`. Even the export named `nix-store` is
a disposable directory. QEMU starts with `-S` and never receives `cont`.
There is no kernel, user, PAM, guest shell, host GPU, network or existing
VM input. Children run with an empty environment. The probe reaps its
children and removes the scratch tree on exit. Never feed it driver
state, a real store export, a booted guest or credentials.

## What the smoke check proves

The probe sends HMP commands through QMP and checks both the QMP envelope
and returned text. With a writable raw root, QMP returned success with
the HMP diagnostic `Error: Device 'drive1' is writable but does not support snapshots`.
The probe requires that negative control. An empty migration blocker list
alone would miss this failure.

With qcow2, each row uses a new QEMU process and new virtiofs daemons
against the same files. QTest writes and reads a guest RAM byte.
`qemu-io` independently writes and checks sector zero while QEMU is down.
The host changes a marker in the writable `shared` export before each run.

| Command | Initial markers | RAM after | Disk after | Host file after |
| --- | ---: | ---: | ---: | ---: |
| `savevm baseline` | 42 | 42 | 42 | 42 |
| `loadvm baseline` | 43 | 42 | 42 | 43 |
| `loadvm baseline` | 44 | 42 | 42 | 44 |

These are checked results. The probe also requires one named internal
snapshot with nonzero VM state and verifies that QEMU stayed paused.
One local run stored 778,969 bytes and took 24 ms to save and 18 and
16 ms to load. These are monitor command durations for 32 MiB of mostly
empty RAM on tmpfs. They exclude startup and provide no estimate of
Wayland test speedup.

## Pinned driver and device audit

At `ca50c70`, nixpkgs `5adc50831c259f87faeb09ddf930d43597197473`
selects NixOS test driver 1.1, QEMU for VM tests 11.1.2 and virtiofsd
1.14.0. Source paths below are relative to that nixpkgs tree.

- `nixos/modules/testing/test-instrumentation.nix` selects
  `pkgs.qemu_test`. In `nixos/lib/test-driver/src/test_driver/machine/__init__.py`,
  `Machine.start` connects HMP, QMP and a virtio-serial console. The
  driver tracks shell readiness, console history and socket state in
  Python. `send_monitor_command` returns text. There is no paired driver
  snapshot/restore operation. A restored guest may already have emitted
  the shell greeting that a new driver waits for. Keeping the machine
  directory preserves files only.
- `nixos/modules/virtualisation/qemu-vm.nix` creates an empty ext4
  filesystem on raw scratch space, then converts it to `machine.qcow2`
  on virtio-blk. Linux uses shared memfd RAM and vhost-user-fs for the
  read-only store and writable `shared` and `xchg` exports. A disk overlay
  alone cannot resume RAM or rewind host files. Default virtiofsd
  migration uses `find-paths` and aborts on failures. The lab exercises
  idle backends only, with no guest-open files to resolve.
- The generated headless launchers use q35, 4 CPUs, 4096 MiB RAM, a
  4096 MiB disk, `-vga none -device virtio-gpu-pci`, keyboard, USB tablet,
  RNG, user networking and VDE. The driver adds another RNG and the
  console. The probe retains the headless GPU, input, RNGs, console,
  memfd and share devices with one TCG CPU, a 16 MiB test disk and
  networking omitted. Idle device serialization says nothing about
  live scanout resources, open queues, KVM, VDE, interactive
  `virtio-vga-gl` or passthrough.

For local evidence, the cached [popup](../visual-popup.nix) and
[deferred configure](../visual-deferred-configure.nix) driver configurations
pointed at these launchers. Compare the `-append` lines without executing
either script if both outputs are still present.

```sh
grep -- '-append' \
  /nix/store/0897az1vsn327m76bj8ybnxl0dlgijqq-nixos-vm/bin/run-machine-vm \
  /nix/store/snnzga1c9ajgp1iggg5sig15wkswr0vn-nixos-vm/bin/run-machine-vm
```

The system `init` and registration paths differ. Independently, each
test sets its own `greeterCommand`, imports the test account, starts
its client automatically and searches the whole boot journal. A
checkpoint taken at `scanout_active` could already contain the events
under test. Neither fixture is a safe seed.

## Conditions for a future protocol experiment

Only consider independent protocol observations such as popup geometry,
tracking, initial configure ordering and registry binding. Keep the
original tests and their complete no-flash assertions isolated. Exclude
boot, initrd, login-flash, auth/PAM, sessions, locks, GPU transitions,
presentation, frame callbacks, timed subsurface checks, pacing and
shutdown from reuse.

A future comparison needs one dedicated credential-free closure with
both clients held until explicitly selected. Key the seed by the full
closure, driver, QEMU, CPU, machine, disks and device topology. Require a
quiescent pre-client boundary, fresh writable exports, an independent
disk copy and a verified shell round trip for every restore. Reject stale
journal, frame and output markers. Compare both case orders against cold
runs with identical assertions, including setup, save, copy, reconnect
and cleanup costs. Until those checks pass, this probe is only evidence
about pre-boot storage and device support.
