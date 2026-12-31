# Studio artwork

The Halmasuit wordmark and playback icons come from the approved Studio prototype.
The editor loads both transparent textures once per window. The icons share an
atlas of 25 cells, each 48 × 48 pixels. Keep the order in sync with `Icon`
and the seven cue names in `ui.rs`. The Rust build includes only the two PNGs.

To regenerate them with the locked version of librsvg, run these commands
from the repository root.

```sh
art=design/studio/artwork
ui=crates/halmasuit/src/backdrop/studio/ui
nix shell --inputs-from . nixpkgs#librsvg --command rsvg-convert --width 556 -o "$ui/wordmark.png" "$art/wordmark.svg"
nix shell --inputs-from . nixpkgs#librsvg --command rsvg-convert -o "$ui/icons.png" "$art/icons.svg"
```
