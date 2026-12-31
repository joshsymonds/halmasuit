# Wallpaper events

A fullscreen game on one monitor can dim the wallpaper on the other.
Hosted Niri reports the requested layout and the visible layout separately.
Start dimming on `halmasuit.fullscreen.requested`, finish when the game
takes over, and reverse the effect if the request is canceled.

The system wallpaper spans the desktop. An output name selects **which
event triggers an effect**. A shader controls which pixels change.
A fully covered monitor can skip drawing. The timeline still advances.

## Try it with Hexrain

Add this to a NixOS configuration that already selects a Hexrain bundle.
The exposed tiles turn graphite after 100 ms in fullscreen. Leaving turns
them back to Satin. This also works with a fullscreen browser or movie.

```nix
services.halmasuit.wallpaper.uniforms.stage = {
  kind = "event_track";
  targets = {
    "halmasuit.fullscreen.entered" = {
      value = 2.0;
      delay_ms = 100;
      duration_ms = 700;
    };
    "halmasuit.fullscreen.left" = { value = 3.0; duration_ms = 950; };
  };
};
```

Hexrain exposes one track called `stage`. Its range runs from black (0)
through blue (1) and graphite (2) to the desktop (3). Fractional values
hold the tiles partway through a turn. It keeps its [default turns](hexrain/README.md)
for visual events you omit. For example, locking during the return to
Satin retargets the tiles to graphite. Shutdown ends the sequence.

## Choose a cue

| Fullscreen event | When it fires |
| --- | --- |
| `halmasuit.fullscreen.requested` | The first active workspace wants fullscreen. |
| `halmasuit.fullscreen.entered` | Niri places a fullscreen window above the top layer on at least one output. |
| `halmasuit.fullscreen.released` | The last request goes away, including cancellation before entry. |
| `halmasuit.fullscreen.left` | No output still shows a fullscreen window above the top layer. |

Use `halmasuit.output.DP-1.fullscreen.entered` for one connector. The same
four endings work for every output. Moving between outputs in one update
keeps the desktop-wide state steady. Opening the overview can produce
`left` while the workspace still wants fullscreen. Locking clears both
sets before the lock cue. Unlocking reads the current workspace again.

Each update delivers request changes first and visibility changes second.
For each, individual outputs precede the desktop-wide cue. A changed visual
phase comes last. A request and confirmation can arrive together. No cue
promises a minimum lead time or delays a window, login or shutdown.

| Visual event | When to use it |
| --- | --- |
| `halmasuit.visual.boot` | Start an effect when the wallpaper engine is created. |
| `halmasuit.visual.greeter` | Turn toward the login screen as boot ends or the greeter returns. |
| `halmasuit.visual.desktop` | Start the desktop turn while an opened session starts, or on return to an unlocked desktop. |
| `halmasuit.visual.locked` | React to the active hosted Niri desktop reporting its lock screen. |
| `halmasuit.visual.shutdown` | Start the last turn toward black. |

For a precise lifecycle boundary, bind `halmasuit.luks.prompt`,
`halmasuit.session.opened`, `halmasuit.session.client_first_frame`,
`halmasuit.foreground.session`, `halmasuit.session.ended` or
`halmasuit.foreground.greeter`. The foreground changes only after both
session opening and a nonempty client frame. The first frame and opening
can arrive in either order. Lifecycle events go through the main loop and
are live only. Use `visual.boot` for startup since early lifecycle events
can precede registration. See the [lifecycle names](../crates/halmasuit-events/src/lib.rs)
and [visual cues](../crates/halmasuit/src/wallpaper/cues.rs).

## Compose two effects in GLSL

Save this fragment shader as `focus.glsl`. A pending request darkens the
background a little. The second track takes it the rest of the way after
entry. Either effect can reverse independently.

```glsl
uniform float uIntent;
uniform float uVisible;

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 uv = pixel / iResolution.xy;
    vec3 dusk = mix(vec3(0.06, 0.09, 0.18), vec3(0.22, 0.44, 0.63), uv.y);
    float light = 1.0 - 0.2 * uIntent - 0.6 * uVisible;
    color = vec4(dusk * light, 1.0);
}
```

```nix
services.halmasuit.wallpaper = {
  type = "shader";
  source = ./focus.glsl;
  uniforms = {
    uIntent = {
      kind = "event_track";
      targets = {
        "halmasuit.fullscreen.requested" = { value = 1; duration_ms = 180; };
        "halmasuit.fullscreen.released" = { value = 0; duration_ms = 300; };
      };
    };
    uVisible = {
      kind = "event_track";
      targets = {
        "halmasuit.fullscreen.entered" = { value = 1; delay_ms = 80; duration_ms = 250; };
        "halmasuit.fullscreen.left" = { value = 0; duration_ms = 500; };
      };
    };
  };
};
```

Each track starts at `initial` (default 0). A matching cue schedules a
linear ramp to `value`. Both millisecond fields default to zero. The
current ramp continues during a delay. At the new start time the ramp
picks up from the current value. A newer match replaces any pending
target on that track. Use GLSL `smoothstep(0.0, 1.0, uVisible)` for easing.

For a custom curve or one-shot effect, declare another `uniform float`
and add a binding under `uniforms`. For example, `uAt = { kind = "event_time";
event = "halmasuit.foreground.session"; };` gives the latest timestamp in
`iTime` seconds, or −1 before the first match. Compute age with `iTime - uAt`.
Use `uSeen = { kind = "event_value"; event = "halmasuit.foreground.session"; };`
for a value that starts at 0 and stays at 1 after the first match.

## Play a different video

```nix
services.halmasuit.wallpaper = {
  type = "video";
  source = ./intro.mp4;
  loop = false;
  cues = {
    "halmasuit.foreground.session" = { source = ./desktop.mp4; delay_ms = 150; };
    "halmasuit.foreground.greeter" = { source = ./intro.mp4; loop = false; };
  };
};
```

Each clip loops by default. A one-shot holds its last frame until the next
switch. A newer matching event replaces a delayed switch. The same
sandboxed decoder starts the selected clip from the beginning, with the
last texture available while the new frame decodes. Set
`continue_if_current = true` on a cue to skip the restart if its source
path and loop setting already match when the cue becomes due. This lets
a greeter keep the intro playing on first entry and restore it after a
different desktop clip. There is no crossfade.
Use a shader or Hexrain when the wallpaper must animate before video
decoding is available during boot.

## Trust and observability

These events run inside the unprivileged compositor. System configuration
selects trusted GLSL and local video paths. Shaders run on the compositor's
GPU context. The sandboxed decoder receives a file descriptor. No event
supplies a path, command or executable code. There is no new D-Bus method
or broker operation.

Only the foreground, mapped hosted desktop supplies fullscreen hints.
Other inner compositors still receive lifecycle effects. The hints carry
connector names and state, with no inner app names, titles or PIDs.
They are client-controlled appearance data. They grant no authority over
authentication, lock acknowledgement, input or foreground selection.

To watch changes while testing a theme, run
`journalctl -b -u halmasuit -f -o cat | grep --line-buffered -E 'wallpaper cue|wallpaper_uniform_applied|switched clip'`.
A uniform marker records scheduling. Actual presentation depends on the
next redraw and whether the wallpaper is visible.
