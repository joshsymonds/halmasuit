# Record an uncut login or boot

From the repository root on an x86-64 NixOS host with KVM, a Mesa render
node at `/dev/dri/renderD128` and the flake inputs in cache, run

```sh
tests/film/record "/dev/shm/film-$$"
```

To record from the disk unlock prompt through login, system lock, real
reauthentication and shutdown, add `--boot` before the directory. A full
take can exceed 30 GiB. Use `--unlock` to run the same login and lock,
recording only from the second greeter through the resumed desktop. Use a short path to fit the VM socket names.

Use a fresh directory on a fast local filesystem. Check available memory
before using tmpfs. Each update costs 4,096,000 bytes, about 234 MiB/s at
60 Hz. Allow space for an uncapped virtual display, the VM, and variable
startup times. Keep the directory private. It contains VM state, logs and
test inputs. The script creates a local Nix output link there.

The driver boots a disposable continuity desktop and types the public
fixture passphrase into the initrd prompt for a real LUKS side volume.
It checks the mapper, renderer credentials and greeter. By default filming begins at
the greeter. The driver types the test login, checks the PAM session, Niri
and DMS, and ends the recording after the bar and unlocked desktop are
present. It verifies the foreground and wallpaper stage sequences and
rechecks renderer identity. System lock stays enabled. In boot mode
the driver waits for the second greeter's buffered overlay before typing
and verifies that the original renderer survives the return to Niri.

The VM uses the production compositor, hosted Niri and virgl. Qt Quick
uses software rendering for DMS to avoid a corrupted strip in the GL
bar. The desktop has passed the first-run tour and skips Niri's startup
key sheet. There is no kernel log overlay, camera marker or in-renderer
recording. No host desktop is involved.

## Timing and review

A private session bus connects the host listener to QEMU's only display.
It imports the current DMA-BUF with EGL and reads the whole output on
each `UpdateDMABUF` during the take. QEMU waits for the reply. A bounded
writer queue can stall the display if storage falls behind. Encoding
runs after the VM exits.

- `frames.tsv` records host monotonic microseconds at the start of each
  readback, then the time through readback including any queue wait.
- `marks.jsonl` records driver actions and observations on the same host
  clock. Service and journal checks can lag the visible change.
- `flips.jsonl` contains guest DRM flip windows and the interval spanning
  the desktop change, on the guest clock. Boot mode saves a
  longer sample in `through-resume.jsonl`. Virtual flips can exceed 60 Hz.
- `uncut.mp4` is silent H.264 with one frame per recorded update, including
  repeats. The first timestamp becomes zero. The last frame lasts until
  the end mark. The encoder decodes the file and checks every timestamp,
  the dimensions and the duration.
- `report.json` counts gaps exceeding one and two 60 Hz periods. Each
  stage runs to the next mark. A gap crossing a boundary counts in both
  stages and once in the whole. The final hold is reported separately.
  Check `black_frames` for fully black RGB frames and `largest_changes` for
  the ten biggest sampled RGB changes between successive frames. These
  review points include intentional transitions. Frame numbers start at zero.

Inspect the original size, especially the top edge as the bar arrives.
For a failed run check `driver.log` and `listener.log`. To repeat encoding
from retained raw data, run `$take/tools/python/bin/python tests/film/encode.py "$take"`
from the repository root. The recorder measures what QEMU delivers. It
cannot certify physical scanout or replace the separate login-flash gate.

## Check the unlock turn

Both `--boot` and `--unlock` run `tests/film/unlock.py` on the raw RGBA file after
encoding. Recheck an existing boot take with `python3 -B tests/film/unlock.py "$take"`.
It follows the default Hexrain gray-to-blue transition on an empty desktop
from the return key through the last desktop frame. It samples below the
bar on every update, including those too brief for a video player to show.
It rejects a return to gray after a blue flash, a missing transition or a
truncated run. The thresholds are specific to this fixture.

A slow host can stall QEMU during readback. Check the reported gaps,
readback times and `display_timeouts` count before drawing any
conclusions about the compositor. Use an idle host for timing comparisons.
