# Try Halmasuit on NixOS

Use a test machine with a working NixOS flake and a boot menu you can
reach. This preview changes early boot, sign-in and locking. **Keep a
known-good generation** with your current display manager and disk unlock
path. Verify that you can select it before you start. Save your current
host configuration and `flake.lock` together.

[Compatibility](#compatibility) · [Install](#install) · [First boot](#first-boot) ·
[Troubleshooting](#troubleshooting) · [Roll back](#roll-back)

## Compatibility

The reference setup is x86_64 Linux with the flake's pinned nixpkgs,
a systemd initrd and one active login. The flake also defines aarch64
packages. The VM evidence below is for x86_64.

| Area | What to expect | Evidence and limits |
| --- | --- | --- |
| Desktop | The profile supplies patched `niri-hosted` and `dms-hosted` for the Niri session, shell and DankGreeter. | [Continuity](../tests/continuity.nix) exercises software rendering, real PAM, DMS startup and logout. Other session commands need their own integration. |
| Mesa | The profile defaults to `"mesa"` for hosts using Mesa, including Intel and AMD. | [Backend settings](../nix/module.nix) select userspace libraries. Check the kernel driver and firmware for your GPU. VM coverage cannot certify a physical card. |
| NVIDIA | Select `"nvidia"` with the matching host driver and initrd EGL plugins. | [Unit checks](../tests/halmasuit-nvidia-egl-env.nix) verify wiring. [Physical measurements](nvidia-boot-handoff.md) show link retraining can blank a panel before Halmasuit starts drawing. |
| VM | Use `"software"` for CPU rendering with a virtual DRM device such as `virtio-gpu-pci`. | [Login](../tests/login-flash.nix) checks PID and frame continuity. [Handover](../tests/halmasuit-session-handover.nix) exercises nested niri and DMS. Headless tests cannot establish panel behavior. |
| Multiple GPUs | One DRM card drives the outputs. Pin `drmDevice` if autodetection chooses the wrong card. | [Card selection](../tests/halmasuit-multi-drm.nix) uses two virtual cards. [Separate rendering](../tests/halmasuit-render-node.nix) exercises a CPU copy with vgem and vkms. |
| Displays | One login panel. Hosted Niri has per-monitor workspaces and fullscreen. | [Two heads](../tests/halmasuit-session-handover.nix) are tested side by side at scale 1. Layout is fixed at startup. Connect displays before boot. Niri cannot change physical modes or add a newly plugged display. |
| Lock and users | System lock covers the login. Multiple desktops and concurrent logins are separate opt-ins. | [Lock](../tests/halmasuit-system-lock.nix) and [user switching](../tests/halmasuit-fast-switch.nix) have separate tests. Fast switching changes device access system-wide. |

## Install

### 1. Check the account and boot environment

Run these for the intended login, replacing `alice` throughout.

```sh
id -u alice
id -g alice
```

**Both numbers must be at least 1000.** The [broker](../crates/halmasuit-session/src/session_leader.rs)
checks the PAM account's UID and **primary** GID. A user with UID 1000
and primary group `users` (GID 100) cannot start a session. Adding a
supplementary group does not change the primary GID.

Prefer a test account with a dedicated group. For an existing declaration
of `alice` with an eligible UID, the following assigns a primary group.
Check that the name and number are free first. Review file ownership and
group access before changing an existing account.

```nix
{
  users.groups.alice.gid = 1200;
  users.users.alice.group = "alice";
}
```

The module also reserves separate system accounts and matching groups
for the compositor (998) and greeter (999). Check for collisions. Pick
unused system IDs with `services.halmasuit.compositorUid` and
`services.halmasuit.greeterUid` if necessary.

Keep the host's existing encrypted volume configuration. Check free
space on the boot partition for a larger initrd and your fallback.
Disable your existing display manager (including greetd, GDM or SDDM)
and turn off Plymouth for this trial. The profile requires
`services.greetd.enable` and `services.displayManager.enable` to be false.

### 2. Import the profile

Merge this fragment into your host flake. Keep your existing `nixpkgs`
input, system settings and other modules. Replace `workstation` and
`./configuration.nix` with your host name and module path.

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable"; # Keep your host pin.
  inputs.halmasuit.url = "github:joshsymonds/halmasuit";

  outputs = { nixpkgs, halmasuit, ... }: {
    nixosConfigurations.workstation = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        halmasuit.nixosModules.continuity
      ];
    };
  };
}
```

[Continuity](../nix/continuity.nix) imports the [base module](../nix/module.nix)
and sets `services.halmasuit.fromInitrd.enable`. Leave
`services.halmasuit.enable` off. That option selects the mutually exclusive
rootfs-only setup. No separate Niri or DMS module is required. Remove
duplicate shell autostarts and standalone session launchers for the trial.
The hosted launcher preserves the parent Wayland socket. Standalone
`niri --session` tries to own the display itself.

### 3. Prepare the GPU and keyboard

Load the host's actual KMS driver in the initrd. For example, on a Mesa
host that uses `amdgpu`, merge this into its NixOS configuration.

```nix
{
  boot.initrd.kernelModules = [ "amdgpu" ];
}
```

For Intel use the driver your host already uses, such as `i915`. For
NVIDIA keep your host's NVIDIA driver and modesetting configuration.
This example uses `hardware.nvidia.package` through the module default.

```nix
{ pkgs, ... }: {
  boot.initrd.kernelModules = [ "nvidia" "nvidia_modeset" "nvidia_drm" ];
  services.halmasuit.rendering = {
    backend = "nvidia";
    extraInitrdStorePaths = [ pkgs.egl-wayland pkgs.egl-gbm ];
  };
}
```

For a VM with virtio GPU, set `services.halmasuit.rendering.backend = "software";`
instead. Halmasuit still needs a connected DRM output.

On NVIDIA, review the host's `video` group before deploying. By default,
members have persistent device access. To separate that access, set
`services.halmasuit.rendering.nvidiaDeviceGid` to an unused fixed GID.
The module creates `halmasuit-nvidia` and assigns it to the greeter service.
Add individual accounts only if they need persistent access, including
clients using nodes without logind ACLs. Reboot and confirm the NVIDIA
nodes have mode `0660`, the compositor UID and the intended GID. Check
the active session ACLs and test login on the target hardware.

#### Boot integrity

Protect firmware settings, boot entries, kernel arguments, kernel and
initrd against unauthorized changes. Use a verified boot chain that
covers the initrd and its configuration. Review package sources, cache
signing keys, the PAM stack and any custom greeter or agent. The host
must enforce these policies before Halmasuit receives credentials.
Keep a trusted fallback boot entry and a separate
[recovery console](desktop-reference.md#recovering-a-missing-desktop).

For interactive disk unlock, include your keyboard's host controller
driver in the initrd too. The module includes common keyboard drivers.
The prompt uses the host compositor's default XKB layout, which can
differ from your Niri layout. Leave the LUKS file options unset for
[interactive unlock](../tests/visual-phase-b-luks-interactive.nix).

#### Unattended unlock

**Never put a passphrase in a Nix expression or store path.** Provision
a root-only runtime file separately in the initrd before the agent
starts. Bind its release to the trusted boot configuration. Both file
options now require an explicit volume list, including the public
`insecureTestPassphraseFile` fixture. Existing unattended deployments
must add that list before upgrading.

```nix
services.halmasuit.luks = {
  passphraseRuntimePath = "/run/keys/root";
  passphraseVolumes = [ "/dev/disk/by-uuid/12345678-1234-1234-1234-123456789abc" ];
};
```

Replace the example with the exact device string following `cryptsetup:`
in the initrd request. Every listed volume receives the same key. Aliases
and patterns do not match. Other volumes need a separate unlock method.
Test a cold boot with recovery access before relying on unattended boot.

### 4. Build for the next boot

From the host flake directory, track any new modules in Git. Lock the
inputs and check that the build succeeds before staging it for boot.

```sh
nix flake lock
nixos-rebuild build --flake .#workstation
sudo nixos-rebuild boot --flake .#workstation
```

Keep the reviewed `flake.lock` so you can reproduce the selected revision.
Save your work and reboot into the new generation. A live `switch` cannot
move the running display server into the initrd.

## First boot

1. Look for Hexrain. If systemd asks for a disk passphrase, type it and
   press **Enter**. **Backspace** edits and **Esc** cancels. Four dots
   mean the field has input of any length. Silent requests show no dots.
2. Sign in at DankGreeter using the **Niri** entry supplied by Halmasuit
   (`halmasuit-niri.desktop`). Check the panel, keyboard, pointer and
   fullscreen behavior on each display.
3. In a terminal inside Niri, run `halmasuitctl status`, then
   `halmasuitctl lock`. Authenticate at the greeter to return to the
   same windows. Log out and check that the login panel returns.

A lock reports success after a protected frame has been presented on
every output. A timeout leaves the login parked with presentation
unconfirmed. Stay at the machine until you can verify the lock.
`halmasuitctl watch` follows changes. There is no unlock command.
Forced sleep can bypass logind's delay for lock presentation.

## Troubleshooting

**Ctrl+Alt+Shift+Esc** shows phase and broker status. **Esc** closes
the overlay. Try **Ctrl+Alt+F2** for a text console if available, or use
an existing remote login. The default deployment expects tty1 to be
active at startup. Try **Ctrl+Alt+F1** to return. If you set
[`services.halmasuit.homeVt`](../tests/vt-cooperative-switch.nix), use the
corresponding function key and keep any getty off that VT.

The optional **Ctrl+Alt+K** kernel log view
(`services.halmasuit.diagnostic.kernelLog`) is disabled by default.
Enabling it exposes kernel messages at the console even while locked.

```sh
systemctl status halmasuit.service halmasuit-greeter.socket halmasuit-session.socket
sudo journalctl -b -u halmasuit -u halmasuit-luks -u 'halmasuit-greeter@*' -u halmasuit-session
```

After rollback, use `-b -1` for the previous boot if the journal persisted.
The broker is socket activated and exits when idle.

| Symptom | Check |
| --- | --- |
| Build rejects the configuration | Check display manager settings, conflicting rootfs and initrd options, or reserved IDs. Compare your nixpkgs revision with [the lock file](../flake.lock). |
| No wallpaper or wrong GPU | Check early driver loading and EGL errors. Match `/dev/dri/by-path/` to your connected GPU. For example, `services.halmasuit.drmDevice = "pci:0000:01:00.0";` pins one card. `rendering.primaryOutput` selects a connector such as `"DP-3"` on that card. |
| Disk prompt ignores typing | Check the initrd USB controller and keyboard modules. Use the previous generation to recover. |
| Login returns to the panel | Recheck both account IDs. Compare `session_opened` and `session_client_first_frame` in the journal. The foreground needs both, in either order. Check the session entry and user units below. |
| Desktop appears without a shell | As the login user, inspect `systemctl --user status halmasuit-niri.service dms.service` and `journalctl --user -b -u halmasuit-niri -u dms`. Check for another DMS autostart. |

## Roll back

1. Reboot and choose the known-good NixOS generation in the boot menu.
   This also restores its initrd and display manager for that boot.
2. Restore your saved host configuration and lock file, including the
   previous display manager and any account changes. Selecting a boot
   entry leaves the flake on disk unchanged.
3. Run `sudo nixos-rebuild boot --flake .#workstation` with the restored
   configuration. Reboot and verify ordinary unlock and sign-in before
   removing any generations.

Share results in [Hardware Reports](https://github.com/joshsymonds/halmasuit/discussions/categories/general).
Include the locked Halmasuit revision, kernel, GPU, driver, backend,
connector layout and the last working stage. Redact account names,
hostnames, serials and private paths. Use [private reporting](../SECURITY.md)
for suspected security problems.
