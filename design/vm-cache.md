# What invalidates a VM gate?

The sweep still asks Nix for every result. Reuse requires the same output
path and an available successful build. Changing this packaging itself moves
58 of the 60 paths once. The two independent lab gates keep their paths.

## Measurements on x86_64-linux

I compared `drvPath` and `outPath` for each gate in the Justfile, six per
evaluator. Both measures gave the same counts. Each column compares clean
and edited copies with the **same** packaging. These counts measure cache
invalidation. Elapsed time also depends on the store, builders and load.

| Isolated edit on the 60-gate tree | 983390b | Per-package inputs |
| --- | ---: | ---: |
| Restore only Cargo.lock and crates/halmasuit-luks from 9361926 | 58 | 16 |
| Append a comment to tests/fixtures/wallpaper-shader.glsl | 50 | 4 |
| Append a comment to crates/halmasuit/src/frame_audit.rs | 50 | 32 |

The 16 gates include the standalone unlock test and guests with the agent
in their initrd. The shader goes directly to `vt-cooperative-switch`,
`halmasuit-observability` and both Phase B shader gates. Rust includes that
fixture only under `cfg(test)`. The 32 frame-audit consumers include three
seat-lab builds. All 50 compositor gates still need a new result when shared
compositor code changes, including `login-flash`.

## Why the previous sweep built 50 gates

All 50 distinct VM builds in the December 29 universal sweep log match
983390b derivations. Of the 50, 42 used the changed compositor and one ran
the LUKS agent alone. The remaining seven were three shutdown probes,
`run-pam-auth` and the three standalone session gates. Ten results were
already available. Build counts reflect which checks were warm.

* From 1a60bfa to 9361926, 49 of 59 paths changed, covering the compositor.
* bbba2a3 changed 57 of 59. Alongside real compositor changes it added a
  LUKS build dependency on an already locked PNG crate. Every Rust package
  consumed every member manifest and the whole lock, both through its source
  and through a common vendor derivation. Replaying that commit with the
  new packaging on both sides moved 50 paths. All seven independent Rust
  gates above stayed stable.
* 983390b added `continuity` and changed none of the 59 existing paths.

For example, `nix-store -qR` on the VM derivations showed that the compositor,
LUKS agent and shutdown probe all used `3mk2sah5ql77…-cargo-vendor-dir.drv`.
With separate inputs the isolated LUKS edit keeps the shutdown phase 0
derivation/output prefixes at `7mw93mqrz4…` / `hzrlx1a4iq…`. Previously
they moved from `0i0l1wb84l…` / `b451skhiil…` to `ncg235cyqg…` / `hl0z2r55im…`.

The upstream tree at 2c5660b also ships a separate backdrop editor.
Only that package enables the editor module and studio GL helper in Nix.
Edits to these files must invalidate the editor and leave the VM gates
unchanged. Shared renderer code still reaches all three builds.

## Guardrails

`nix/rust-sources.nix` follows Cargo.lock edges including build, dev,
optional, platform-specific and patched dependencies. Each package gets its
selected local trees and inherited workspace entries, with the same lock
subset supplied to the source and Nix vendoring. Shared profiles, Cargo
configuration, toolchain, build flags and native libraries remain inputs.
Cargo can trim unused workspace edges offline. The full workspace lock
remains authoritative. Unused edges present in a reachable lock entry can
still cause conservative rebuilds.

On the 983390b tree I compared `cargo tree --edges normal,build,features` against
the locked workspace for 21 package/feature combinations. Versions and
features matched. Across the production and debug compositor, broker and
LUKS packages, Nix runtime references matched. The 18 executables differed
in embedded dependency metadata and symbol tables (`.dep-v0`, `.symtab`).
Their executable code and runtime data matched.

Run `just rust-inputs` for package and vendor path checks (part of
`just check`) or `just vm-cache-check` for five representative VM paths.
Both use disposable source copies. The latter also changes the visual
assertion helper and checks that its consumer invalidates. Neither boots
a guest. The full gate remains `just test-vm`.
