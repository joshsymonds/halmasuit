# Horizon

Watch dawn travel down the mountain. Light touches the summit
before the sun clears the ridge. At sign-in six swifts rise over the
lake as the path of sunlight moves across the water. At lock, mist
rolls up the valley. Unlock clears it to reveal the same morning.
The sun sets beyond the far shore at shutdown.

Run these from the repository root with the Halmasuit preview CLI.

```sh
halmasuit backdrop validate backdrops/horizon
halmasuit backdrop preview backdrops/horizon
halmasuit backdrop render backdrops/horizon horizon.png --size 1152x648 --heads 1 --ms 5200
```

Try `--heads 2 --ms 5600` for a panorama in morning light. The heads share
one skyline and one sun. Between cues, the stars twinkle,
clouds drift, the reflected light shifts and mist moves over the water.
A trout breaks the surface occasionally. Its first leap starts at
9.45 seconds in the replay. Later jumps vary in timing and direction.
The flight track runs on the first desktop cue. It stays at its
endpoint through lock and unlock so the flock never flies backward.

Horizon is original work by the Halmasuit contributors, licensed under
MIT OR Apache-2.0. The shader draws the entire scene without external assets.
