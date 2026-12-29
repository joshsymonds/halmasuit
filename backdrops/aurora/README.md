# Aurora

A ribbon of northern light unfolds over a midnight mountain range.
The disk unlock prompt brings up a violet glow. The greeter opens the
curtains in mint and turquoise, then the light softens and spreads out
over the desktop. Lock draws the folds back into violet. Unlock restores
the desktop colors and shutdown fades the whole sky to black.

Run these commands from the repository root.

```sh
halmasuit backdrop validate backdrops/aurora
halmasuit backdrop preview backdrops/aurora
halmasuit backdrop render backdrops/aurora aurora.png --size 1152x648 --heads 1 --ms 2500
```

Use `--heads 2` for a panorama. The sky spans the entire desktop.
Keep `wallpaper.json` and `main.glsl` together when copying the backdrop.
The [event tracks](../../design/wallpaper-events.md) in the manifest
control brightness (`uGlow`), curtain spread (`uSpread`) and color
(`uViolet`). Each runs from 0 to 1.

Original shader and choreography by the Halmasuit contributors.
Available under [MIT](../../LICENSE-MIT) or
[Apache-2.0](../../LICENSE-APACHE), at your option.
