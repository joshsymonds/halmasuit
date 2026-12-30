# Early Hexrain for the Gnomon one-shot

Apply `tests/lib/gnomon-early.patch` after `gnomon-handoff.patch` and
`gnomon-matched.patch` in the temporary host tree. It imports

```nix
(import (inputs.halmasuit.outPath + "/nix/lab/gop/early.nix") {
  inherit (inputs) halmasuit;
})
```

The module supplies the systemd 262 x64 UKI stub and initrd reporter.
Build and sign the resulting UKI through the usual one-shot path. The
module never selects a boot entry. The existing survival module stays
read-only. The early patch leaves the matched experiment's timings alone.

The frame uses the left 2560×1440 viewport of a 5120×1440 scene at
0 ms and stage 1, downsampled to 1024×768 BGR0 assuming full-panel
stretch. The host patch sets the same initial stage and disables BGRT
replay. Layout, scaling, renderer differences and elapsed time can affect
the first compositor frame.

After measurement, the stub checks the default profile, embedded command
line, absence of custom arguments and splash, unchanged console and mode,
the saved Gnomon BGRT bitmap identity, live RGB match and black surround.
The December 29 probe found an occupied bottom eighth. Its contents are
unknown. In that case the stub leaves all 96 rows alone. It never draws
from screen reads. One BLT avoids waiting or leaving an intermediate fade
on failure. A firmware error may still leave a partial update. The stub
continues boot without retry.

Look in the initrd journal for `halmasuit-early blt=ok rows=672` or
`rows=768`. A failed attempt reports `blt=failed`. With both probe
records present, no early line means no attempt. These are firmware
return values. Only film can establish visible retention through takeover.

Run `just lab-gop-test` for native guards. To exercise the writer with a
synthetic logo in OVMF, run from the repository root

```sh
frame=$(nix build --impure --no-link --print-out-paths --builders "" --expr '
  let h = builtins.getFlake (toString ./.); in import ./nix/lab/gop/frame.nix {
    pkgs = h.inputs.nixpkgs.legacyPackages.x86_64-linux;
    inherit (h.packages.x86_64-linux) halmasuit hexrain;
  }')
just lab-gop-frame "$frame"
```
