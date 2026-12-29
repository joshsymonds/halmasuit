# Arch Linux boot tests

Run as an unprivileged user on x86_64 Linux with KVM, QEMU with user
networking, mtools, Bash, Git, curl, GNU coreutils, tar, flock and Nix.
On NixOS, `nix shell nixpkgs#qemu_kvm nixpkgs#mtools` supplies the VM tools.
The default guest has 6 vCPUs, 6 GiB of RAM and a sparse 40 GiB disk.
`CPUS`, `RAM` and `HANG_GUARD` (default 45m per boot) override these.
Use a dedicated disposable work directory outside either checkout.
Each invocation writes disks and logs there. Only run trusted source trees.

From the repository root, set `src` to the checkout containing the committed
packaging. Use `src=$PWD` after integration.

```sh
src=$(realpath ../arch)
rev=$(git -C "$src" rev-parse HEAD)
work=$(mktemp -d)
tests/arch/run "$work" prepare
tests/arch/run "$work" build "$src" "$rev"
tests/arch/run "$work" test "$src" "$rev"
tests/arch/run "$work" early "$src" "$rev"
```

* **prepare** checks a pinned Arch cloud image against its SHA-256, boots
  through GRUB and runs a full pacman upgrade on a disposable overlay.
  This step is independent of packaging. Re-run it if the rolling mirrors
  retire packages referenced by this image's sync databases. Doing so
  invalidates the build. The base disk and commit can be reused for retries.
  Arch packages and network dependencies still depend on mirror availability.
* **build** calls `packaging/arch/stage` for the selected Git commit.
  Every package starts on its own fresh copy of the updated base. The guest
  installs base-devel and the declared dependencies, then runs unprivileged
  `makepkg --check` with the staged source date. The system package build
  also installs the three local dependencies. The first builder exports a
  separate test client and a renderer built with `frame_audit` after packaging.
  Each output is a raw tar disk. To examine package metadata use, for example,
  `tar tf "$work/halmasuit.tar"`. The host never mounts guest filesystems.
* **test** installs all four packages in a fresh guest and runs the selected
  commit's `verify-installed` before activation. It boots the production units
  into graphical.target with a headless virtio GPU and software rendering.
  Once the packaged greeter has painted, the guest runs the repository's
  greetd client as the greeter user. It checks wrong-password rejection and
  a real PAM login with the UID and password from `tests/lib/test-user.nix`.
  The test user gets a matching primary GID and no administrative groups.
  It checks logind, the packaged Niri process, both conditions for the
  foreground swap, every renderer thread's capability sets and a single
  renderer PID across login. This exercises the protocol directly and
  does not type into the greeter.
* A second boot repeats login with a service-private bind mount of the
  audit renderer. The test requires a contiguous stream from frame zero
  through a frame after the swap and runs `tests/lib/visual.py`'s
  `assert_no_flash_stream` on that entire interval. Production must emit
  no audit frames. The NixOS login-flash gate remains separate.
* **early** is an explicit additional test. It builds a separate mkinitcpio
  image, verifies its contents, and boots that image twice. Without
  `halmasuit.early=1` the renderer must start on the root filesystem. With
  the flag, the same renderer PID must cross switch_root, reach the greeter
  and survive login. This uses an unencrypted guest and checks PID continuity
  and session events. It does not exercise passphrase entry or physical GPUs.
* Both paths return to the stock initramfs and boot multi-user.target,
  disable the display manager, restore the original target and tty1,
  uninstall the packages and reboot to verify recovery.

The guest runs a cloud-init per-boot script with read-only inputs and a
dedicated serial output. There are no host directory shares, forwarded
ports or host service changes. A missing success marker fails the boot.
Inspect `$work/PHASE.log` for guest checks and `$work/PHASE.console` for
the kernel and cloud-init. The overlays assume a clean guest shutdown.
Discard the work directory after a host crash.

Run the event verifier's positive and negative controls without a VM with
`PYTHONPATH=tests/lib python3 -B tests/arch/test_login.py`.
