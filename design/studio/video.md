# Studio video playback

Select a video in the inspector. **Loop clip** and **Export fallback**
apply to the asset across all its cues. Import a PNG first to select it
as the backend decoder fallback. The attached command
`{"op":"video","loop":false,"fallback":"file-1"}` uses image asset file-1.
Set fallback to null to clear it. Studio retains the last complete frame
and reports missing media so you can relink it.

Use one `Media::default()` per player and a separate instance for an offline
snapshot. Resolve project-relative paths before calling `frame`. Keep the
source files stable for that instance. Importing or relinking media, reloading,
opening a project and replaying a snapshot clear cached pixels and timing,
even if a replacement uses the same path.

Use one nonnegative project time in milliseconds for both sides of a
transition. Subtract the start of each clip’s uninterrupted run. Repeated
cues and hold keep its origin. A clip switch starts at zero. Automatic
video-to-video switches cut at the cue. Sample each source once
per render and share the returned RGBA image across heads. The first video
frame starts at clip zero, including when the audio track starts earlier.
Studio ignores audio and rotation metadata. It rounds to microseconds and
uses the last presentation timestamp at or before the requested instant.
This preserves uneven frame intervals. The stream duration defines the end
when available, otherwise the last frame's timestamp plus its duration does.

- Use the asset’s `loop` flag (default true). At the exact end playback wraps
  to frame zero. With repeat off the last frame remains visible indefinitely.
- For live preview pass `exact = false`. Retry on `WouldBlock` at the current
  clock time, including while paused. Keep the previous complete presentation
  or show the configured fallback until all inputs are ready. A late result
  can populate the cache but can only be returned for its own time interval.
- For captures and offline replay pass `exact = true` on a background thread.
  This waits for the selected frame or returns an error. Report missing or
  invalid media and failed commands to the author. A fallback image cannot
  serve as an exact video capture.

## Dependencies and limits

Put FFmpeg 8's `ffprobe` and `ffmpeg` on Studio's PATH. Use trusted local
files with fixed dimensions and strictly increasing frame timestamps.
The first request scans the first video stream with ffprobe, so startup
cost grows with clip length. Probe output is capped at 8 MiB. Each child
gets 15 seconds. Changing a slot's path or dropping the player signals cancellation
and the worker kills and reaps any outstanding child.

The first event of each uninterrupted video run identifies its decoder slot.
A slot retires when its last visible layer disappears.
Repeated cues and holds share a slot. Separate imports of the same file
and returns after a switch can seek independently during overlapping fades.
Each occupied slot has one worker, a one-job queue and two cached batches of up to 16 frames or
32 MiB each. A single RGBA frame must fit that limit. Budget extra memory
for in-flight output, conversion, FFmpeg and any images the caller retains.
The live path prefetches an adjacent batch and coalesces intervening seeks
by checking the latest request after completion. Fast scrubs, large frames
and slow decoding can outrun this cache. Pause for an exact preview.

The unit tests in `crates/halmasuit/src/backdrop/studio/media.rs` generate
temporary FFV1 and H.264 clips with FFmpeg's test source. They cover loop
and hold boundaries, missing media, variable intervals, a delayed video
track, reverse seeks, continuous two-clip requests and paused blends of
five and seven runs at distinct or identical paths. Sequential raw RGBA
output provides an independent reference for seek checks.
