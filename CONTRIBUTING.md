# Contributing to Halmasuit

[Ask a question](https://github.com/joshsymonds/halmasuit/discussions/categories/q-a),
[propose an idea](https://github.com/joshsymonds/halmasuit/discussions/categories/ideas)
or [file a reproducible bug](https://github.com/joshsymonds/halmasuit/issues/new/choose).
Send suspected vulnerabilities through [private reporting](SECURITY.md).

## Backdrops

Start with the [backdrop guide](design/backdrops.md) and the
[Aurora](backdrops/aurora/) and [Horizon](backdrops/horizon/) examples.
Use [wallpaper events](design/wallpaper-events.md) to time changes to
boot, the greeter, the desktop, lock and shutdown.

- Include editable source, attribution and license terms for every asset.
  Only submit work you have permission to distribute.
- Follow the guide's preview steps. Check a single display and a wide
  two-display canvas. Look for distracting motion behind prompts, visible
  joins, abrupt reversals and unnecessary GPU work when the scene settles.
- Describe how to reproduce the preview, the dimensions and renderer you
  used, and any performance measurements. Use a clean scene without
  personal data. Share early designs in
  [Show and tell](https://github.com/joshsymonds/halmasuit/discussions/categories/show-and-tell).

## Code

Use Nix with flakes enabled. Enter the development shell at the repository
root and run the local checks.

```sh
nix develop
just check
```

The shell supplies the pinned Rust tooling. Follow the workspace lints
and keep changes focused. Start a regression fix with a failing test.
Use Rust unit tests for local invariants and focused NixOS VM tests for
observable behavior. New login tests should import
[the VM user](tests/lib/test-user.nix), use real PAM and set a qualifying
primary GID as in [continuity](tests/continuity.nix). Keep test credentials
in disposable guests.

Run relevant checks on a Linux host with KVM. For example, these exercise
the profile and login path.

```sh
just test-vm-only continuity
just test-vm-only login-flash halmasuit-session-handover
```

Linked worktrees take turns at batch boundaries for `just test-vm`,
`just test-vm-only` and `just pacing`. The default is at most two concurrent
VM jobs per batch. Use `just test-vm 1` on a busy host. Each batch reports
its queue time and elapsed runtime separately. Independent clones and
direct Nix invocations do not share the queue.

Use `just test-vm-drive <name>` for interactive VM debugging.
`login-flash` checks the production compositor PID across broker launch.
A second guest checks the PID and every audited frame from startup through
the first visible session frame. The handover test exercises nested niri,
DMS, lock and repeat login. Preserve both gates and their
`assert_no_flash_stream` checks. Headless tests cannot verify a physical panel.
Run `just check` during development and reserve one full `just test-vm`
sweep for the integrated change. See the [Justfile](Justfile).

`just check` probes Rust package invalidation. Run `just vm-cache-check`
to compare VM derivations and output paths after isolated edits without
booting guests. See [VM cache measurements](design/vm-cache.md) for the
inputs each gate needs and the cost of changing the packaging itself.

## Pull requests

Use signed, atomic commits (`git commit -S`). Describe the observable
change, link relevant issues and report the commands and results, including
what you could not verify. Call out changes to boot, device access,
authentication or locking. **Flag any change to the privileged
`halmasuit-session` boundary for security review.** Keep PAM in the
broker and all compositor threads unprivileged. See the
[threat model](ARCHITECTURE.md#security-analysis).

[Hardware Reports](https://github.com/joshsymonds/halmasuit/discussions/categories/general)
are useful even when everything works. Include the locked revision,
kernel, GPU and driver, monitor connections, modes, backend and which
stages you tried. The [install guide](design/getting-started.md#troubleshooting)
lists diagnostics and redaction guidance.
