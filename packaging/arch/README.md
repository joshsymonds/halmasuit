# Experimental Arch Linux packages

These packages are for disposable tests. Use the [boot test driver](../../tests/arch/) before trying a real login machine. No packages have been submitted to the AUR.

## Boot test interface

Run `packaging/arch/stage /absolute/new/directory [commit]` in the checkout.
It creates four self-contained makepkg directories pinned to that commit
(default HEAD). Run makepkg as an unprivileged builder in each directory,
installing build dependencies first. Install the four packages together.

| Directory and package | Installed interface |
| --- | --- |
| halmasuit | /usr/bin/halmasuit{,-bootstrap,-session,-input,-greeter-supervisor,-wallpaper,-tty-graphics,-luks} and halmasuitctl |
| niri-hosted | /usr/lib/halmasuit/bin/niri |
| dms-hosted | /usr/lib/halmasuit/bin/dms, /usr/share/halmasuit/dms and /usr/share/halmasuit/hexrain |
| halmasuit-system | halmasuit.service, /etc/pam.d/halmasuit, /usr/bin/halmasuit-niri-session, opt-in mkinitcpio hook halmasuit |

For a fresh disposable root with no display manager enabled, enable only
`halmasuit.service` (alias `display-manager.service`) and boot graphical.target.
It owns tty1 and pulls in halmasuit-{input,greeter,session}.socket.
Use a normal login with UID and primary GID >= 1000. Sysusers allocates
halmasuit-compositor and halmasuit-greeter dynamically. Preserve the package
manager's sysusers and tmpfiles hooks. The greeter offers only hosted Niri.
Use a systemd service drop-in on halmasuit.service for GPU overrides, e.g.
`Environment=LIBGL_ALWAYS_SOFTWARE=1` in [Service] for software rendering.

The three binary packages can build in parallel. Install those local packages
before building halmasuit-system. Its exact-version dependencies on halmasuit,
niri-hosted and dms-hosted are local only. Exclude those three from any
`pacman -S` list derived from makepkg --printsrcinfo. Build each package
from its own folder with `SOURCE_DATE_EPOCH=$(cat ../SOURCE_DATE_EPOCH) makepkg --check`.
Do not reuse a shared SRCDEST for the local snapshot unless you copy it there.

The system package also installs each integrated `backdrops/*/wallpaper.json`
shader project under `/usr/share/halmasuit/backdrops/`. The compositor reads
the generated absolute-path manifest named `runtime.json` beside the original.

## Build and install in a disposable x86_64 Arch root

Use a clean Arch builder with base-devel and an unprivileged makepkg user.
Stage on the checkout machine and transfer the resulting directories together
with SOURCE_DATE_EPOCH. The PKGBUILDs in this checkout are templates. Only
`stage` substitutes the immutable commit and SHA-256 of its Git archive.
Uncommitted edits are excluded. Review the commit before staging it.

In the staged directory run the following as the builder, with sudo available
to install dependencies in the disposable root.

```bash
set -eu
export SOURCE_DATE_EPOCH="$(cat SOURCE_DATE_EPOCH)"
for p in halmasuit niri-hosted dms-hosted; do
    (cd "$p" && makepkg --syncdeps --check)
done
sudo pacman -U {halmasuit,niri-hosted,dms-hosted}/*.pkg.tar.zst
(cd halmasuit-system && makepkg --syncdeps --check)
sudo pacman -U halmasuit-system/*.pkg.tar.zst
```

On a separate test machine install the four archives in one `pacman -U`
transaction. Keep them together across upgrades. Pin the same Arch repository
snapshot, package set, makepkg.conf and packager for repeated builds. Retain
the .BUILDINFO records. The build needs network for checksummed upstream
sources, Cargo.lock and go.sum dependencies. The Niri fork uses its own
patched Smithay and a statically linked libdisplay-info 0.3.0. This avoids
replacing the system ABI or standalone Niri/DMS commands. The Niri and DMS
patches come directly from nix/. Package names and versions describe a
local preview. No AUR repository is required.

Run `packaging/arch/check` in the source tree. In a clean Arch root after
installing the packages and before enabling a display manager, run
`bash packaging/arch/verify-installed` with binutils and systemd installed.
It checks the installed services, runtime ownership, sockets, loader dependencies
and hosted executables. A second invocation can take a directory extracted
with `lsinitcpio -x /absolute/path/to/image` to check the early userspace too.
Use the independent tests/arch boot driver for real login and handoff testing.

## Security and session model

* Only the socket-activated halmasuit-session broker authenticates a login.
  The Arch PAM service follows the local password and faillock rules with
  empty passwords disabled. It includes system-local-login for account,
  password and session handling, including pam_systemd. This preview supports
  local password users. Review site-specific MFA, homed and keyring policies
  before use. Quickshell on Arch links libpam for its own modules. The hosted
  greeter uses greetd IPC and system locking uses the broker.
* The broker, input helper and greeter supervisor accept only the compositor
  peer on their 0600 systemd sockets. /run/halmasuit-ids is generated by
  PID 1 from the dedicated local service accounts. Each must have a private
  primary group, IDs 100–999, nologin shell and no supplementary groups.
  Do not reuse those accounts or grant them device groups. Bootstrap opens
  the seat, drops IDs, groups and capabilities and execs the renderer in place.
  Never run the renderer as root or add file capabilities or setuid bits.
* /run/halmasuit is setgid 2755, owned by the renderer with the greeter's
  group. /run/halmasuit-greeter is private 0700. The greeter's only entry
  launches the PAM user's halmasuit-niri-session. It preserves the upstream
  display, starts Niri without --session, imports the nested display into
  the user manager and starts DMS after readiness. Keep any standalone DMS
  autostart disabled in this login. Test with an uncustomized user first.
* Hexrain is the default. For a rootfs shader, set both variables below in
  a root-owned /etc/halmasuit/renderer.env and reboot after confirming both
  files exist. Keep this file and every referenced file outside user-writable
  directories. Early graphics always use the packaged Hexrain configuration.

```ini
HALMASUIT_WALLPAPER_CONFIG=/usr/share/halmasuit/backdrops/aurora/runtime.json
HALMASUIT_WALLPAPER_PATH=/usr/share/halmasuit/backdrops/aurora/main.glsl
```

## Explicit activation and recovery

Use a disposable machine with working tty2 or serial recovery and a known
good boot entry. Record the original display-manager alias, enabled units,
default target and tty1 masks. Do not install alongside another active login
manager. From a text boot, disable the existing display manager by its actual
unit name and disable any separately enabled greetd. Check that
/etc/systemd/system/display-manager.service is free. Reserve tty1 only while
using Halmasuit. The following commands are manual, for the test root only.

```sh
sudo systemctl mask getty@tty1.service autovt@tty1.service
sudo systemctl enable halmasuit.service
```

Boot with `systemd.unit=graphical.target`. Inspect
`journalctl -b -u 'halmasuit*'`, `systemctl status halmasuit.service` and
`halmasuitctl status` inside the session. The desktop uses the default Niri
bindings. Install alacritty and fuzzel for the default terminal and launcher.
Check login, `halmasuitctl lock`, unlock and logout before trying early boot.

To roll back, boot the original kernel and initramfs with
`systemd.unit=multi-user.target` and without `halmasuit.early=1`. Use tty2 or
the serial console. Run `sudo systemctl disable halmasuit.service` (also
disables seat-ready), unmask only the tty1 units you masked, then restore
the previous display manager and default target if changed. Remove the
optional boot entry and image before removing packages. After a text boot
with all Halmasuit units inactive, use
`sudo pacman -R halmasuit-system dms-hosted niri-hosted halmasuit` if desired.
Leave system identities reserved. Reboot into the original setup.

## Optional Mesa initramfs

Experimental. First verify the rootfs deployment. Use a separate boot entry
and output image. Keep the stock image untouched. The hook is available via
/etc/initcpio/install/halmasuit and runs only if explicitly added. Use the
systemd, kms and keyboard hooks and sd-encrypt for encrypted root. Ensure
MODULES includes the correct GPU and keyboard drivers for the test machine.
Avoid other splash programs. For a standard Arch linux kernel, after checking
free space and that the output name is unused, run

```sh
sudo mkinitcpio -k /boot/vmlinuz-linux -A halmasuit -g /boot/initramfs-halmasuit.img
lsinitcpio /boot/initramfs-halmasuit.img
```

Select this image and add `halmasuit.early=1` only to the experimental entry.
It includes the Mesa stack, input data, same bootstrap and renderer, tty1
helper, interactive LUKS agent and numeric service IDs. It embeds no passphrase
or PAM broker. The systemd console password path stays available without the
flag. Rootfs publishes /run/halmasuit-seat-ready only after the three sockets,
D-Bus and the ID comparison succeed. Rebuild the separate image after any
kernel, graphics, Halmasuit or account change. Never reuse it on another root.

The packaging checks cover construction and unit validation. They cannot
establish PID/frame continuity, physical input or GPU operation, interactive
unlock or a working login. Keep the login-flash gate. This preview omits the
FFmpeg 8 video decoder on Arch's FFmpeg 9, proprietary GPU initrd setup,
multi-user seat policy and any unattended passphrase path.
