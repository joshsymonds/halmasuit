# Hanami

A seed glows in the soil. At the disk prompt, roots trace their way
underground. Two leaves unfurl at the greeter. When the desktop opens,
the sapling branches out and a wave of blossom runs through the crown.
Petals drift in the breeze and butterflies visit the tree.

Lock closes the flowers and brings out fireflies. Unlock opens the
flowers on the same tree. At shutdown the leaves turn amber and scatter.

From a checkout in a Wayland session, run the following as your desktop user.

```sh
nix shell .#halmasuit-backdrop
halmasuit backdrop validate backdrops/hanami
halmasuit backdrop preview backdrops/hanami
halmasuit backdrop render backdrops/hanami hanami.png --size 1152x648 --heads 1 --ms 6400
```

## Choreography

The [event tracks](../../design/wallpaper-events.md) for the seed, roots,
shoot and crown each grow once. The greeter and desktop also target
earlier stages so a machine without graphical disk unlock still grows
a complete tree. Only the blossom and night tracks reverse at lock.
Shutdown has its own autumn track. The wind, butterflies and fireflies
use the running clock, so the scene stays alive between events.

The tree spans one continuous canvas. The branches stretch with the
layout while the flower sizes follow the display height. Try `--heads 2`
to check the canopy across two outputs.

Original shader and choreography by the Halmasuit contributors.
Available under [MIT](../../LICENSE-MIT) or
[Apache-2.0](../../LICENSE-APACHE), at your option.
