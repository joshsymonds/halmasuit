# Record one uncut sign-in

From the repository root on an x86-64 NixOS host with KVM, a Mesa render
node at `/dev/dri/renderD128` and the flake inputs in cache, run

```sh
tests/film/record "/dev/shm/film-$$"
```

Use a fresh directory on a fast local filesystem. Check available memory
before using tmpfs. Each update costs 4,096,000 bytes, about 234 MiB/s at
60 Hz. Allow space for an uncapped virtual display, the VM, and variable
startup times. Keep the directory private. It contains VM state, logs and
test inputs. The script creates a local Nix output link there.

The driver boots a disposable continuity desktop and types the public
fixture passphrase into the initrd prompt for a real LUKS side volume.
It checks the mapper, renderer credentials and greeter. Filming begins at
the greeter. The driver types the test login, checks the PAM session, Niri
and DMS, and ends the recording after the bar and unlocked desktop are
present. It verifies the foreground and wallpaper stage sequences and
rechecks renderer identity. System lock stays enabled. The take ends
before any subsequent lock or logout.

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
  the desktop change, on the guest clock. Virtual flips can exceed 60 Hz.
- `uncut.mp4` is silent H.264 with one frame per recorded update, including
  repeats. The first timestamp becomes zero. The last frame lasts until
  the end mark. The encoder decodes the file and checks every timestamp,
  the dimensions and the duration.
- `report.json` counts gaps exceeding one and two 60 Hz periods. Each
  stage runs to the next mark. A gap crossing a boundary counts in both
  stages and once in the whole. The final hold is reported separately.

Inspect the original size, especially the top edge as the bar arrives.
For a failed run check `driver.log` and `listener.log`. To repeat encoding
from retained raw data, run `$take/tools/python/bin/python tests/film/encode.py "$take"`
from the repository root. The recorder measures what QEMU delivers. It
cannot certify physical scanout or replace the separate login-flash gate.
